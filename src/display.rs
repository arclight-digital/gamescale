//! Detection and application over org.gnome.Mutter.DisplayConfig, the
//! interface gdctl wraps but years older than gdctl, so this runs on GNOME
//! releases that never shipped it.
//!
//! EVERY logical monitor is captured, not just the primary: the XWayland scale
//! factor is global and only drops to 1 when every monitor is at 1.0. And a
//! configuration replaces the whole layout, so a monitor left out of it is a
//! monitor switched off: everything detected must be replayed.
//!
//! Scales are recorded as Python's repr of the double mutter reported, its
//! shortest round-tripping form, so 1.3333333730697632 survives verbatim.

use std::collections::HashMap;
use std::path::Path;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};
#[cfg(any(debug_assertions, feature = "test-display"))]
use std::{
    path::PathBuf,
    process::{Command, Stdio},
};

use crate::fsx;
use crate::state::Monitor;
use crate::util::{log, py_repr, warn};

/// gdctl's numeric -> CLI spelling. gdctl 50.5 has 6 and 7 backwards (mutter's
/// enum is 6 = flipped-180, 7 = flipped-270), but state files already store
/// these names, so the spelling stays. Only the numbers reach mutter.
const TRANSFORM: [&str; 8] = [
    "normal",
    "90",
    "180",
    "270",
    "flipped",
    "flipped-90",
    "flipped-270",
    "flipped-180",
];

pub fn transform_name(value: u32) -> Option<&'static str> {
    TRANSFORM.get(value as usize).copied()
}

pub fn transform_value(name: &str) -> Option<u32> {
    TRANSFORM.iter().position(|n| *n == name).map(|i| i as u32)
}

/// Transforms whose logical size is the mode's with width and height swapped.
fn swapped(transform: u32) -> bool {
    transform % 2 == 1
}

const VERIFY: u32 = 0;
const TEMPORARY: u32 = 1;
const LOGICAL_LAYOUT_MODE: u32 = 1;

/// gdctl accepts a scale within this of a supported one and substitutes the
/// supported value; mutter itself rejects an unsupported scale outright.
const SCALE_TOLERANCE: f64 = 0.1;

/// Why the display program said no. Code 2 is mutter refusing a
/// configuration; 1 is anything else.
#[derive(Debug, Clone, PartialEq)]
pub struct Fail {
    pub code: i32,
    pub msg: String,
}

fn fail<T>(msg: impl Into<String>, code: i32) -> Result<T, Fail> {
    Err(Fail {
        code,
        msg: msg.into(),
    })
}

// ---------------------------------------------------------------------------
// What mutter reports, and what it is sent, in plain types: the bus is a trait
// so the logic below is tested against a fake one.
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct ModeInfo {
    pub id: String,
    pub width: i32,
    pub height: i32,
    pub scales: Vec<f64>,
    pub current: bool,
    pub preferred: bool,
}

#[derive(Clone, Debug)]
pub struct MonitorInfo {
    pub connector: String,
    pub modes: Vec<ModeInfo>,
}

#[derive(Clone, Debug)]
pub struct LogicalInfo {
    pub x: i32,
    pub y: i32,
    pub scale: f64,
    pub transform: u32,
    pub primary: bool,
    pub connectors: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct CurrentState {
    pub serial: u32,
    pub monitors: Vec<MonitorInfo>,
    pub logical: Vec<LogicalInfo>,
    pub layout_mode: Option<u32>,
    pub supports_changing_layout_mode: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LogicalConfig {
    pub x: i32,
    pub y: i32,
    pub scale: f64,
    pub transform: u32,
    pub primary: bool,
    /// (connector, mode id)
    pub monitors: Vec<(String, String)>,
}

pub trait Bus {
    fn current_state(&self) -> Result<CurrentState, String>;
    fn apply_config(
        &self,
        serial: u32,
        method: u32,
        logical: &[LogicalConfig],
        layout_mode: Option<u32>,
    ) -> Result<(), String>;
    /// MonitorsChanged, one message per signal, for as long as the bus lives.
    fn monitors_changed(&self) -> Option<mpsc::Receiver<()>>;
}

// ---------------------------------------------------------------------------
// The logic, over any Bus.
// ---------------------------------------------------------------------------

struct ModeChoice {
    id: String,
    size: (i32, i32),
    scales: Vec<f64>,
}

/// connector -> the mode to keep using, and the scales it supports.
fn modes_by_connector(monitors: &[MonitorInfo]) -> HashMap<String, ModeChoice> {
    let mut found = HashMap::new();
    for m in monitors {
        let current = m.modes.iter().rev().find(|x| x.current);
        let preferred = m.modes.iter().rev().find(|x| x.preferred);
        if let Some(mode) = current.or(preferred) {
            found.insert(
                m.connector.clone(),
                ModeChoice {
                    id: mode.id.clone(),
                    size: (mode.width, mode.height),
                    scales: mode.scales.clone(),
                },
            );
        }
    }
    found
}

/// A record on its way to mutter.
#[derive(Clone, Debug)]
struct Rec {
    connectors: Vec<String>,
    scale: f64,
    primary: bool,
    x: i32,
    y: i32,
    transform: u32,
}

fn parse_record(m: &Monitor) -> Result<Rec, Fail> {
    let text = m.record();
    let transform = transform_value(&m.transform).ok_or_else(|| Fail {
        code: 1,
        msg: format!("unknown transform {:?}", m.transform),
    })?;
    let malformed = || Fail {
        code: 1,
        msg: format!("malformed record {text:?}"),
    };
    Ok(Rec {
        connectors: m.conns.split(',').map(String::from).collect(),
        scale: m.scale.parse().map_err(|_| malformed())?,
        primary: m.primary,
        x: m.x.parse().map_err(|_| malformed())?,
        y: m.y.parse().map_err(|_| malformed())?,
        transform,
    })
}

/// The supported scale to use, which mutter will accept as given.
fn snap_scale(scale: f64, supported: &[f64], quiet: bool) -> Result<f64, Fail> {
    let mut best: Option<(f64, f64)> = None;
    for &candidate in supported {
        let distance = (scale - candidate).abs();
        if distance > SCALE_TOLERANCE {
            continue;
        }
        if best.is_none_or(|(_, d)| distance < d) {
            best = Some((candidate, distance));
        }
    }
    let Some((best, _)) = best else {
        return fail(
            format!("scale {} is not supported by this monitor", py_repr(scale)),
            2,
        );
    };
    if best != scale && !quiet {
        log(format!(
            "scale {} -> {}, the nearest supported",
            py_repr(scale),
            py_repr(best)
        ));
    }
    Ok(best)
}

fn logical_size(rec: &Rec, mode: &ModeChoice, layout_mode: u32) -> (i32, i32) {
    let (mut w, mut h) = mode.size;
    if swapped(rec.transform) {
        (w, h) = (h, w);
    }
    if layout_mode != LOGICAL_LAYOUT_MODE {
        return (w, h);
    }
    // At scale 1 this is the mode itself, so the common case cannot round.
    // Python's round(): ties to even.
    (
        (w as f64 / rec.scale).round_ties_even() as i32,
        (h as f64 / rec.scale).round_ties_even() as i32,
    )
}

/// Lays the monitors out edge to edge, preserving their existing order.
/// Monitors sharing an x coordinate are a vertical stack; anything else is a
/// row. mutter requires logical monitors to tile exactly, so this is the
/// arithmetic gdctl's --right-of would otherwise do.
fn pack(mut records: Vec<Rec>, modes: &HashMap<String, ModeChoice>, layout_mode: u32) -> Vec<Rec> {
    let first_x = records.first().map(|r| r.x);
    let vertical = records.iter().all(|r| Some(r.x) == first_x);
    records.sort_by_key(|r| if vertical { r.y } else { r.x });
    let mut offset = 0;
    for rec in &mut records {
        let (w, h) = logical_size(rec, &modes[&rec.connectors[0]], layout_mode);
        (rec.x, rec.y) = if vertical { (0, offset) } else { (offset, 0) };
        offset += if vertical { h } else { w };
    }
    records
}

fn apply_recs(
    bus: &dyn Bus,
    state: &CurrentState,
    mut records: Vec<Rec>,
    method: u32,
    pack_layout: bool,
) -> Result<(), Fail> {
    let modes = modes_by_connector(&state.monitors);
    for rec in &mut records {
        for c in &rec.connectors {
            if !modes.contains_key(c) {
                return fail(format!("monitor {c} is not connected"), 2);
            }
        }
        rec.scale = snap_scale(rec.scale, &modes[&rec.connectors[0]].scales, false)?;
    }
    let layout_mode = state.layout_mode.unwrap_or(LOGICAL_LAYOUT_MODE);
    if pack_layout {
        records = pack(records, &modes, layout_mode);
    }
    let logical: Vec<LogicalConfig> = records
        .iter()
        .map(|r| LogicalConfig {
            x: r.x,
            y: r.y,
            scale: r.scale,
            transform: r.transform,
            primary: r.primary,
            monitors: r
                .connectors
                .iter()
                .map(|c| (c.clone(), modes[c].id.clone()))
                .collect(),
        })
        .collect();
    let props = state.supports_changing_layout_mode.then_some(layout_mode);
    // Includes a stale serial, which means the displays changed under us.
    bus.apply_config(state.serial, method, &logical, props)
        .or_else(|e| fail(format!("mutter rejected the configuration: {e}"), 2))
}

pub fn read_with(bus: &dyn Bus) -> Result<Vec<Monitor>, Fail> {
    let state = bus
        .current_state()
        .or_else(|e| fail(format!("cannot read display state: {e}"), 1))?;
    state
        .logical
        .iter()
        .map(|l| {
            let Some(name) = transform_name(l.transform) else {
                // A transform the state file cannot carry could not be put back.
                return fail(format!("unknown transform {}", l.transform), 1);
            };
            Ok(Monitor {
                conns: l.connectors.join(","),
                scale: py_repr(l.scale),
                primary: l.primary,
                x: l.x.to_string(),
                y: l.y.to_string(),
                transform: name.into(),
            })
        })
        .collect()
}

/// Verify first either way, so nothing moves on a config mutter refuses.
pub fn apply_with(
    bus: &dyn Bus,
    records: &[Monitor],
    pack_layout: bool,
    verify_only: bool,
) -> Result<(), Fail> {
    let recs = records
        .iter()
        .map(parse_record)
        .collect::<Result<Vec<_>, _>>()?;
    if recs.is_empty() {
        return fail("nothing to apply", 1);
    }
    let state = bus
        .current_state()
        .or_else(|e| fail(format!("cannot read display state: {e}"), 1))?;
    apply_recs(bus, &state, recs.clone(), VERIFY, pack_layout)?;
    if !verify_only {
        apply_recs(bus, &state, recs, TEMPORARY, pack_layout)?;
    }
    Ok(())
}

/// Puts every logical monitor back at `scale`. True if any had moved.
///
/// mutter never writes a TEMPORARY configuration down, so anything that makes
/// it re-derive the layout from its own store (a suspend/resume, a hotplug, a
/// VT switch) silently restores the scale the session started with, while the
/// font and cursor compensation survives in gsettings.
pub fn hold_with(bus: &dyn Bus, scale: f64) -> Result<bool, Fail> {
    let state = bus
        .current_state()
        .or_else(|e| fail(format!("cannot read display state: {e}"), 1))?;
    // Against the scale mutter would snap to, not the one asked for: comparing
    // against the request would call an exactly-applied layout "moved" on
    // every signal, and each re-assert emits another one.
    let modes = modes_by_connector(&state.monitors);
    let mut moved = false;
    for l in &state.logical {
        let supported = l
            .connectors
            .first()
            .and_then(|c| modes.get(c))
            .map(|m| m.scales.clone())
            .unwrap_or_else(|| vec![scale]);
        if (l.scale - snap_scale(scale, &supported, true)?).abs() > 1e-9 {
            moved = true;
            break;
        }
    }
    if !moved {
        return Ok(false);
    }
    let records: Vec<Rec> = state
        .logical
        .iter()
        .map(|l| Rec {
            connectors: l.connectors.clone(),
            scale,
            primary: l.primary,
            x: l.x,
            y: l.y,
            transform: l.transform,
        })
        .collect();
    apply_recs(bus, &state, records.clone(), VERIFY, true)?;
    apply_recs(bus, &state, records, TEMPORARY, true)?;
    Ok(true)
}

/// Holds `scale` until the run file stops naming this run. Ownership is
/// re-read immediately before every re-assert, not only on the tick:
/// restoring clears the run file BEFORE it moves the display, so the layer
/// putting your desktop back is never fought by this one.
pub fn watch_with(bus: &dyn Bus, scale: f64, run_file: &Path, run_id: &str, tick: Duration) {
    let owned = || fsx::read_owner(run_file).as_deref() == Some(run_id);
    let signals = bus.monitors_changed();
    let mut pending: Option<Instant> = None;
    let mut next_tick = Instant::now() + tick;
    let mut failures = 0;
    loop {
        let wake = pending.map_or(next_tick, |p| p.min(next_tick));
        let wait = wake.saturating_duration_since(Instant::now());
        let got = match &signals {
            Some(rx) => rx.recv_timeout(wait),
            None => {
                std::thread::sleep(wait);
                Err(RecvTimeoutError::Timeout)
            }
        };
        match got {
            // mutter emits several of these while it settles, and our own
            // apply emits one more; act once, after the dust.
            Ok(()) => {
                pending = Some(Instant::now() + tick);
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => {
                // No more signals; keep ticking until the run ends.
                if let Some(p) = pending {
                    std::thread::sleep(p.saturating_duration_since(Instant::now()));
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
        let now = Instant::now();
        if pending.is_some_and(|p| p <= now) {
            pending = None;
            if !owned() {
                return;
            }
            match hold_with(bus, scale) {
                Ok(true) => {
                    warn(format!("display moved off {}; put it back", py_repr(scale)));
                    failures = 0;
                }
                Ok(false) => failures = 0,
                Err(e) => {
                    warn(&e.msg);
                    // A display that refuses us three times running is one we
                    // are not going to win against.
                    failures += 1;
                    if failures >= 3 {
                        warn("giving up holding the layout");
                        return;
                    }
                }
            }
        }
        if next_tick <= now {
            next_tick = now + tick;
            if !owned() {
                return;
            }
        }
        if matches!(got, Err(RecvTimeoutError::Disconnected)) && signals.is_some() {
            // The receiver is gone for good: fall back to plain ticking.
            return watch_ticks(&owned, tick);
        }
    }
}

fn watch_ticks(owned: &dyn Fn() -> bool, tick: Duration) {
    while owned() {
        std::thread::sleep(tick);
    }
}

// ---------------------------------------------------------------------------
// The real bus.
// ---------------------------------------------------------------------------

mod dbus {
    use super::*;
    use zbus::blocking::{Connection, Proxy};
    use zbus::zvariant::{OwnedValue, Value};

    type Props = HashMap<String, OwnedValue>;
    type Spec = (String, String, String, String);
    type ModeT = (String, i32, i32, f64, f64, Vec<f64>, Props);
    type MonT = (Spec, Vec<ModeT>, Props);
    type LogT = (i32, i32, f64, u32, bool, Vec<Spec>, Props);
    type StateT = (u32, Vec<MonT>, Vec<LogT>, Props);

    pub struct Mutter {
        proxy: Proxy<'static>,
    }

    fn flag(props: &Props, key: &str) -> bool {
        matches!(props.get(key).map(|v| &**v), Some(Value::Bool(true)))
    }

    impl Mutter {
        pub fn connect() -> Result<Mutter, String> {
            let conn = Connection::session().map_err(|e| e.to_string())?;
            let proxy = zbus::blocking::proxy::Builder::new(&conn)
                .destination("org.gnome.Mutter.DisplayConfig")
                .and_then(|b| b.path("/org/gnome/Mutter/DisplayConfig"))
                .and_then(|b| b.interface("org.gnome.Mutter.DisplayConfig"))
                .map(|b| b.cache_properties(zbus::proxy::CacheProperties::No))
                .and_then(|b| b.build())
                .map_err(|e| e.to_string())?;
            Ok(Mutter { proxy })
        }
    }

    impl Bus for Mutter {
        fn current_state(&self) -> Result<CurrentState, String> {
            let (serial, monitors, logical, props): StateT = self
                .proxy
                .call_with_flags(
                    "GetCurrentState",
                    zbus::proxy::MethodFlags::NoAutoStart.into(),
                    &(),
                )
                .map_err(|e| e.to_string())?
                .ok_or("no reply")?;
            Ok(CurrentState {
                serial,
                monitors: monitors
                    .into_iter()
                    .map(|(spec, modes, _)| MonitorInfo {
                        connector: spec.0,
                        modes: modes
                            .into_iter()
                            .map(|(id, width, height, _, _, scales, p)| ModeInfo {
                                id,
                                width,
                                height,
                                scales,
                                current: flag(&p, "is-current"),
                                preferred: flag(&p, "is-preferred"),
                            })
                            .collect(),
                    })
                    .collect(),
                logical: logical
                    .into_iter()
                    .map(|(x, y, scale, transform, primary, specs, _)| LogicalInfo {
                        x,
                        y,
                        scale,
                        transform,
                        primary,
                        connectors: specs.into_iter().map(|s| s.0).collect(),
                    })
                    .collect(),
                layout_mode: match props.get("layout-mode").map(|v| &**v) {
                    Some(Value::U32(m)) => Some(*m),
                    _ => None,
                },
                supports_changing_layout_mode: flag(&props, "supports-changing-layout-mode"),
            })
        }

        fn apply_config(
            &self,
            serial: u32,
            method: u32,
            logical: &[LogicalConfig],
            layout_mode: Option<u32>,
        ) -> Result<(), String> {
            type MonCfg = (String, String, HashMap<String, Value<'static>>);
            let logical: Vec<(i32, i32, f64, u32, bool, Vec<MonCfg>)> = logical
                .iter()
                .map(|l| {
                    (
                        l.x,
                        l.y,
                        l.scale,
                        l.transform,
                        l.primary,
                        l.monitors
                            .iter()
                            .map(|(c, m)| (c.clone(), m.clone(), HashMap::new()))
                            .collect(),
                    )
                })
                .collect();
            let mut props: HashMap<String, Value<'static>> = HashMap::new();
            if let Some(m) = layout_mode {
                props.insert("layout-mode".into(), Value::U32(m));
            }
            self.proxy
                .call_with_flags::<_, _, ()>(
                    "ApplyMonitorsConfig",
                    zbus::proxy::MethodFlags::NoAutoStart.into(),
                    &(serial, method, logical, props),
                )
                .map(|_| ())
                .map_err(|e| e.to_string())
        }

        fn monitors_changed(&self) -> Option<mpsc::Receiver<()>> {
            let signals = self.proxy.receive_signal("MonitorsChanged").ok()?;
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                for _ in signals {
                    if tx.send(()).is_err() {
                        break;
                    }
                }
            });
            Some(rx)
        }
    }
}

// ---------------------------------------------------------------------------
// The backend the rest of gamescale talks to: mutter itself, or, for the test
// suites, an external program called the way 2.x called its python one. That
// one exists only in debug builds and builds with the `test-display` feature:
// a release binary has no way to hand the display to another program.
// ---------------------------------------------------------------------------

pub enum Display {
    Native,
    #[cfg(any(debug_assertions, feature = "test-display"))]
    External(PathBuf),
}

impl Display {
    pub fn from_env() -> Display {
        #[cfg(any(debug_assertions, feature = "test-display"))]
        if let Some(cmd) = std::env::var_os("GAMESCALE_DISPLAY_CMD")
            && !cmd.is_empty()
        {
            return Display::External(cmd.into());
        }
        Display::Native
    }

    #[cfg(any(debug_assertions, feature = "test-display"))]
    fn external(cmd: &Path, args: &[String], quiet: bool) -> Command {
        let mut c = Command::new(cmd);
        c.arg("-").args(args).stdin(Stdio::null());
        if quiet {
            c.stderr(Stdio::null());
        }
        c
    }

    fn mutter() -> Result<dbus::Mutter, Fail> {
        dbus::Mutter::connect().or_else(|e| fail(format!("cannot reach mutter: {e}"), 1))
    }

    /// Every logical monitor, in mutter's order. Errors are reported here.
    pub fn read(&self) -> Result<Vec<Monitor>, Fail> {
        match self {
            Display::Native => {
                let r = Self::mutter().and_then(|m| read_with(&m));
                if let Err(e) = &r {
                    warn(&e.msg);
                }
                r
            }
            #[cfg(any(debug_assertions, feature = "test-display"))]
            Display::External(cmd) => {
                let out = Self::external(cmd, &["read".into()], false)
                    .stdout(Stdio::piped())
                    .output()
                    .map_err(|e| Fail {
                        code: 1,
                        msg: e.to_string(),
                    })?;
                if !out.status.success() {
                    return fail("display program failed", out.status.code().unwrap_or(1));
                }
                // `IFS=$'\t' read -r conns scale prim x y transform`: the last
                // field takes the rest of the line.
                Ok(String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .filter_map(|line| {
                        let f: Vec<&str> = line.splitn(6, '\t').collect();
                        let get = |i: usize| f.get(i).copied().unwrap_or("").to_string();
                        (!get(0).is_empty()).then(|| Monitor {
                            conns: get(0),
                            scale: get(1),
                            primary: get(2) == "yes",
                            x: get(3),
                            y: get(4),
                            transform: get(5).trim_end_matches('\t').to_string(),
                        })
                    })
                    .collect())
            }
        }
    }

    /// Verified before applied. `pack` lays the monitors out edge to edge
    /// (applying); without it coordinates are replayed as recorded
    /// (restoring). Quiet: the caller decides what to say.
    pub fn apply(&self, records: &[Monitor], pack: bool, verify_only: bool) -> Result<(), Fail> {
        match self {
            Display::Native => {
                let r = Self::mutter().and_then(|m| apply_with(&m, records, pack, verify_only));
                if let Err(e) = &r {
                    log(&e.msg);
                }
                r
            }
            #[cfg(any(debug_assertions, feature = "test-display"))]
            Display::External(cmd) => {
                let mut args = vec![if verify_only { "verify" } else { "apply" }.to_string()];
                if pack {
                    args.push("--pack".into());
                }
                args.extend(records.iter().map(Monitor::record));
                let status = Self::external(cmd, &args, true)
                    .status()
                    .map_err(|e| Fail {
                        code: 1,
                        msg: e.to_string(),
                    })?;
                if status.success() {
                    Ok(())
                } else {
                    fail("display program refused", status.code().unwrap_or(1))
                }
            }
        }
    }

    /// The keeper. Blocks until the run file stops naming `run_id`.
    pub fn watch(&self, scale: &str, run_file: &Path, run_id: &str) {
        match self {
            Display::Native => {
                let Ok(scale) = scale.parse::<f64>() else {
                    warn(format!("malformed scale {scale:?}"));
                    return;
                };
                match Self::mutter() {
                    Ok(m) => watch_with(&m, scale, run_file, run_id, Duration::from_secs(2)),
                    Err(e) => warn(&e.msg),
                }
            }
            #[cfg(any(debug_assertions, feature = "test-display"))]
            Display::External(cmd) => {
                let args = [
                    "watch".into(),
                    scale.into(),
                    run_file.display().to_string(),
                    run_id.into(),
                ];
                let _ = Self::external(cmd, &args, false).status();
            }
        }
    }
}

#[cfg(test)]
mod tests;
