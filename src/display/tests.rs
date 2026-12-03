//! Ports of detect_test.py and apply_test.py: the display logic against a
//! fake bus, asserting on exactly what would be sent to mutter.

use super::*;
use std::cell::RefCell;

const SCALES: [f64; 5] = [1.0, 1.25, 1.3333333730697632, 1.6666666269302368, 2.0];

fn mode(id: &str, current: bool, preferred: bool) -> ModeInfo {
    ModeInfo {
        id: id.into(),
        width: 2560,
        height: 1600,
        scales: SCALES.to_vec(),
        current,
        preferred,
    }
}

fn monitor(c: &str) -> MonitorInfo {
    MonitorInfo {
        connector: c.into(),
        modes: vec![mode("2560x1600@60.000", true, true)],
    }
}

fn logical(
    conns: &[&str],
    scale: f64,
    transform: u32,
    primary: bool,
    x: i32,
    y: i32,
) -> LogicalInfo {
    LogicalInfo {
        x,
        y,
        scale,
        transform,
        primary,
        connectors: conns.iter().map(|s| s.to_string()).collect(),
    }
}

fn lm(c: &str) -> LogicalInfo {
    logical(&[c], 1.0, 0, true, 0, 0)
}

fn reply(monitors: Vec<MonitorInfo>, logical: Vec<LogicalInfo>) -> CurrentState {
    CurrentState {
        serial: 7,
        monitors,
        logical,
        layout_mode: Some(1),
        supports_changing_layout_mode: true,
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Call {
    serial: u32,
    method: u32,
    logical: Vec<LogicalConfig>,
    layout_mode: Option<u32>,
}

struct Fake {
    state: Result<CurrentState, String>,
    reject_call: Option<usize>,
    calls: RefCell<Vec<Call>>,
}

impl Fake {
    fn new(state: CurrentState) -> Fake {
        Fake {
            state: Ok(state),
            reject_call: None,
            calls: RefCell::new(Vec::new()),
        }
    }
    fn methods(&self) -> Vec<u32> {
        self.calls.borrow().iter().map(|c| c.method).collect()
    }
    fn last(&self) -> Vec<LogicalConfig> {
        self.calls.borrow().last().unwrap().logical.clone()
    }
    fn xy(&self) -> Vec<(i32, i32)> {
        self.last().iter().map(|l| (l.x, l.y)).collect()
    }
}

impl Bus for Fake {
    fn current_state(&self) -> Result<CurrentState, String> {
        self.state.clone()
    }
    fn apply_config(
        &self,
        serial: u32,
        method: u32,
        logical: &[LogicalConfig],
        layout_mode: Option<u32>,
    ) -> Result<(), String> {
        self.calls.borrow_mut().push(Call {
            serial,
            method,
            logical: logical.to_vec(),
            layout_mode,
        });
        if self.reject_call == Some(self.calls.borrow().len()) {
            return Err("mutter said no".into());
        }
        Ok(())
    }
    fn monitors_changed(&self) -> Option<mpsc::Receiver<()>> {
        None
    }
}

fn rec(text: &str) -> Monitor {
    let f: Vec<&str> = text.split(';').collect();
    Monitor {
        conns: f[0].into(),
        scale: f[1].into(),
        primary: f[2] == "yes",
        x: f[3].into(),
        y: f[4].into(),
        transform: f.get(5).copied().unwrap_or("").into(),
    }
}

fn apply(fake: &Fake, recs: &[&str], pack: bool) -> Result<(), Fail> {
    let recs: Vec<Monitor> = recs.iter().map(|r| rec(r)).collect();
    apply_with(fake, &recs, pack, false)
}

fn two() -> Vec<MonitorInfo> {
    vec![monitor("eDP-1"), monitor("HDMI-1")]
}

fn lines(ms: &[Monitor]) -> Vec<String> {
    ms.iter()
        .map(|m| {
            format!(
                "{}\t{}\t{}\t{}\t{}\t{}",
                m.conns,
                m.scale,
                if m.primary { "yes" } else { "no" },
                m.x,
                m.y,
                m.transform
            )
        })
        .collect()
}

// --- detection ---------------------------------------------------------------

#[test]
fn detection() {
    let f = Fake::new(reply(
        vec![monitor("eDP-1")],
        vec![logical(&["eDP-1"], 1.3333333730697632, 0, true, 0, 0)],
    ));
    assert_eq!(
        lines(&read_with(&f).unwrap()),
        ["eDP-1\t1.3333333730697632\tyes\t0\t0\tnormal"]
    );

    let f = Fake::new(reply(
        vec![monitor("HDMI-A-1"), monitor("eDP-1")],
        vec![
            logical(&["HDMI-A-1"], 1.5, 0, false, 1920, 0),
            logical(&["eDP-1"], 1.5, 0, true, 0, 0),
        ],
    ));
    assert_eq!(
        lines(&read_with(&f).unwrap()),
        [
            "HDMI-A-1\t1.5\tno\t1920\t0\tnormal",
            "eDP-1\t1.5\tyes\t0\t0\tnormal"
        ]
    );

    let f = Fake::new(reply(
        two(),
        vec![logical(&["eDP-1", "HDMI-1"], 1.0, 0, true, 0, 0)],
    ));
    assert_eq!(
        lines(&read_with(&f).unwrap()),
        ["eDP-1,HDMI-1\t1.0\tyes\t0\t0\tnormal"]
    );

    let f = Fake::new(reply(
        vec![monitor("DP-2")],
        vec![logical(&["DP-2"], 2.0, 0, false, -1920, -200)],
    ));
    assert_eq!(
        lines(&read_with(&f).unwrap()),
        ["DP-2\t2.0\tno\t-1920\t-200\tnormal"]
    );

    for (v, name) in TRANSFORM.iter().enumerate() {
        let f = Fake::new(reply(
            vec![monitor("eDP-1")],
            vec![logical(&["eDP-1"], 1.0, v as u32, true, 0, 0)],
        ));
        assert_eq!(
            lines(&read_with(&f).unwrap()),
            [format!("eDP-1\t1.0\tyes\t0\t0\t{name}")]
        );
    }
    assert_eq!(TRANSFORM[6], "flipped-270");

    let f = Fake::new(reply(
        two(),
        vec![lm("eDP-1"), logical(&["HDMI-1"], 1.0, 99, false, 0, 0)],
    ));
    assert_eq!(read_with(&f).unwrap_err().code, 1);

    let f = Fake {
        state: Err("no session bus".into()),
        reject_call: None,
        calls: RefCell::new(vec![]),
    };
    assert_eq!(read_with(&f).unwrap_err().code, 1);

    let f = Fake::new(reply(vec![monitor("eDP-1")], vec![]));
    assert!(read_with(&f).unwrap().is_empty());
    assert!(f.calls.borrow().is_empty());
}

// --- applying ----------------------------------------------------------------

#[test]
fn verify_gates_apply() {
    let f = Fake::new(reply(vec![monitor("eDP-1")], vec![lm("eDP-1")]));
    apply(&f, &["eDP-1;1;yes;0;0;normal"], false).unwrap();
    assert_eq!(f.methods(), [VERIFY, TEMPORARY]);

    let mut f = Fake::new(reply(vec![monitor("eDP-1")], vec![lm("eDP-1")]));
    f.reject_call = Some(1);
    assert_eq!(
        apply(&f, &["eDP-1;1;yes;0;0;normal"], false)
            .unwrap_err()
            .code,
        2
    );
    assert_eq!(f.methods(), [VERIFY]);

    let f = Fake::new(reply(vec![monitor("eDP-1")], vec![lm("eDP-1")]));
    apply_with(&f, &[rec("eDP-1;1;yes;0;0;normal")], false, true).unwrap();
    assert_eq!(f.methods(), [VERIFY]);

    let f = Fake::new(reply(
        two(),
        vec![lm("eDP-1"), logical(&["HDMI-1"], 1.0, 0, false, 1920, 0)],
    ));
    apply(
        &f,
        &["eDP-1;1;yes;0;0;normal", "HDMI-1;1;no;1920;0;normal"],
        true,
    )
    .unwrap();
    let calls = f.calls.borrow();
    assert_eq!(calls[0].logical, calls[1].logical);
    assert_eq!(calls[0].layout_mode, calls[1].layout_mode);
}

#[test]
fn payload() {
    let mut state = reply(
        vec![monitor("eDP-1")],
        vec![logical(&["eDP-1"], 1.3333333730697632, 0, true, 0, 0)],
    );
    state.serial = 41;
    let f = Fake::new(state);
    apply(&f, &["eDP-1;1;yes;0;0;normal"], true).unwrap();
    assert_eq!(
        f.calls
            .borrow()
            .iter()
            .map(|c| c.serial)
            .collect::<Vec<_>>(),
        [41, 41]
    );
    assert_eq!(
        f.last(),
        [LogicalConfig {
            x: 0,
            y: 0,
            scale: 1.0,
            transform: 0,
            primary: true,
            monitors: vec![("eDP-1".into(), "2560x1600@60.000".into())]
        }]
    );
}

#[test]
fn packing() {
    let st = || {
        reply(
            two(),
            vec![lm("eDP-1"), logical(&["HDMI-1"], 1.0, 0, false, 1920, 0)],
        )
    };
    let f = Fake::new(st());
    apply(
        &f,
        &["eDP-1;1;yes;0;0;normal", "HDMI-1;1;no;1920;0;normal"],
        true,
    )
    .unwrap();
    assert_eq!(f.xy(), [(0, 0), (2560, 0)]);

    let f = Fake::new(st());
    apply(
        &f,
        &["HDMI-1;1;no;1920;0;normal", "eDP-1;1;yes;0;0;normal"],
        true,
    )
    .unwrap();
    assert_eq!(
        f.last()
            .iter()
            .map(|l| (l.monitors[0].0.as_str(), l.x))
            .collect::<Vec<_>>(),
        [("eDP-1", 0), ("HDMI-1", 2560)]
    );

    let f = Fake::new(st());
    apply(
        &f,
        &["eDP-1;1;yes;0;0;normal", "HDMI-1;1;no;0;1200;normal"],
        true,
    )
    .unwrap();
    assert_eq!(f.xy(), [(0, 0), (0, 1600)]);

    let f = Fake::new(st());
    apply(
        &f,
        &[
            "eDP-1;1.3333333730697632;yes;0;0;normal",
            "HDMI-1;1.3333333730697632;no;1920;0;normal",
        ],
        true,
    )
    .unwrap();
    assert_eq!(f.xy(), [(0, 0), (1920, 0)]);

    for (name, expect) in [
        ("normal", 2560),
        ("90", 1600),
        ("180", 2560),
        ("270", 1600),
        ("flipped", 2560),
        ("flipped-90", 1600),
        ("flipped-270", 2560),
        ("flipped-180", 1600),
    ] {
        let f = Fake::new(st());
        apply(
            &f,
            &[
                &format!("eDP-1;1;yes;0;0;{name}"),
                "HDMI-1;1;no;1920;0;normal",
            ],
            true,
        )
        .unwrap();
        assert_eq!(f.last()[1].x, expect, "{name}");
    }
}

#[test]
fn round_trip_details() {
    let f = Fake::new(reply(
        two(),
        vec![logical(&["eDP-1", "HDMI-1"], 1.0, 0, true, 0, 0)],
    ));
    apply(&f, &["eDP-1,HDMI-1;1;yes;0;0;normal"], false).unwrap();
    assert_eq!(
        f.last()[0]
            .monitors
            .iter()
            .map(|m| m.0.as_str())
            .collect::<Vec<_>>(),
        ["eDP-1", "HDMI-1"]
    );

    let f = Fake::new(reply(
        two(),
        vec![
            logical(&["eDP-1"], 1.0, 0, false, 0, 0),
            logical(&["HDMI-1"], 1.0, 0, true, 1920, 0),
        ],
    ));
    apply(
        &f,
        &["eDP-1;1;no;0;0;normal", "HDMI-1;1;yes;1920;0;270"],
        false,
    )
    .unwrap();
    assert_eq!(
        f.last()
            .iter()
            .map(|l| (l.primary, l.transform))
            .collect::<Vec<_>>(),
        [(false, 0), (true, 3)]
    );

    let f = Fake::new(reply(
        two(),
        vec![lm("eDP-1"), logical(&["HDMI-1"], 1.0, 0, false, 0, 0)],
    ));
    apply(
        &f,
        &[
            "eDP-1;1.3333333730697632;yes;0;0;normal",
            "HDMI-1;1.3333333730697632;no;1440;220;normal",
        ],
        false,
    )
    .unwrap();
    assert_eq!(f.xy(), [(0, 0), (1440, 220)]);
    assert_eq!(
        f.last().iter().map(|l| l.scale).collect::<Vec<_>>(),
        [1.3333333730697632; 2]
    );
}

#[test]
fn mode_selection() {
    let m = MonitorInfo {
        connector: "eDP-1".into(),
        modes: vec![
            mode("2560x1600@240.000", false, true),
            mode("2560x1600@60.000", true, false),
        ],
    };
    let f = Fake::new(reply(vec![m], vec![lm("eDP-1")]));
    apply(&f, &["eDP-1;1;yes;0;0;normal"], false).unwrap();
    assert_eq!(f.last()[0].monitors[0].1, "2560x1600@60.000");

    let m = MonitorInfo {
        connector: "eDP-1".into(),
        modes: vec![mode("2560x1600@60.000", false, true)],
    };
    let f = Fake::new(reply(vec![m], vec![lm("eDP-1")]));
    apply(&f, &["eDP-1;1;yes;0;0;normal"], false).unwrap();
    assert_eq!(f.last()[0].monitors[0].1, "2560x1600@60.000");
}

#[test]
fn refusals() {
    let one = || reply(vec![monitor("eDP-1")], vec![lm("eDP-1")]);
    let f = Fake::new(one());
    apply(&f, &["eDP-1;1.7;yes;0;0;normal"], true).unwrap();
    assert_eq!(f.last()[0].scale, 1.6666666269302368);

    for (r, code) in [
        ("eDP-1;3.7;yes;0;0;normal", 2),
        ("DP-9;1;yes;0;0;normal", 2),
        ("eDP-1;1;yes;0;0;sideways", 1),
        ("eDP-1;x;yes;0;0;normal", 1),
        ("eDP-1;1;yes;a;0;normal", 1),
    ] {
        let f = Fake::new(one());
        assert_eq!(apply(&f, &[r], true).unwrap_err().code, code, "{r}");
        assert!(f.calls.borrow().is_empty(), "{r}");
    }
    let f = Fake::new(one());
    assert_eq!(apply(&f, &[], false).unwrap_err().code, 1);
    let f = Fake {
        state: Err("no bus".into()),
        reject_call: None,
        calls: RefCell::new(vec![]),
    };
    assert_eq!(
        apply(&f, &["eDP-1;1;yes;0;0;normal"], false)
            .unwrap_err()
            .code,
        1
    );
}

#[test]
fn layout_mode() {
    let mut st = reply(
        two(),
        vec![lm("eDP-1"), logical(&["HDMI-1"], 1.0, 0, false, 1920, 0)],
    );
    st.layout_mode = Some(2);
    let f = Fake::new(st);
    apply(
        &f,
        &["eDP-1;2;yes;0;0;normal", "HDMI-1;2;no;1920;0;normal"],
        true,
    )
    .unwrap();
    assert_eq!(f.xy(), [(0, 0), (2560, 0)]);
    assert_eq!(f.calls.borrow().last().unwrap().layout_mode, Some(2));

    let mut st = reply(vec![monitor("eDP-1")], vec![lm("eDP-1")]);
    st.supports_changing_layout_mode = false;
    let f = Fake::new(st);
    apply(&f, &["eDP-1;1;yes;0;0;normal"], false).unwrap();
    assert_eq!(f.calls.borrow().last().unwrap().layout_mode, None);
}

// --- hold ----------------------------------------------------------------------

#[test]
fn hold() {
    let f = Fake::new(reply(vec![monitor("eDP-1")], vec![lm("eDP-1")]));
    assert!(!hold_with(&f, 1.0).unwrap());
    assert!(f.calls.borrow().is_empty());

    let f = Fake::new(reply(
        vec![monitor("eDP-1")],
        vec![logical(&["eDP-1"], 1.3333333730697632, 0, true, 0, 0)],
    ));
    assert!(hold_with(&f, 1.0).unwrap());
    assert_eq!(f.methods(), [VERIFY, TEMPORARY]);
    assert_eq!(f.last()[0].scale, 1.0);

    let f = Fake::new(reply(
        vec![monitor("eDP-1")],
        vec![logical(&["eDP-1"], 1.3333333730697632, 0, true, 0, 0)],
    ));
    assert!(!hold_with(&f, 1.33).unwrap());

    let f = Fake::new(reply(
        two(),
        vec![
            logical(&["eDP-1"], 2.0, 1, false, 0, 0),
            logical(&["HDMI-1"], 2.0, 0, true, 960, 0),
        ],
    ));
    assert!(hold_with(&f, 1.0).unwrap());
    let sent = f.last();
    assert_eq!(sent.iter().map(|l| l.scale).collect::<Vec<_>>(), [1.0, 1.0]);
    assert_eq!(sent[0].transform, 1);
    assert_eq!(
        sent.iter().map(|l| l.primary).collect::<Vec<_>>(),
        [false, true]
    );
    assert_eq!(f.xy(), [(0, 0), (1600, 0)]);

    let f = Fake::new(reply(
        vec![monitor("eDP-1")],
        vec![logical(&["eDP-1"], 2.0, 0, true, 0, 0)],
    ));
    assert_eq!(hold_with(&f, 3.7).unwrap_err().code, 2);
    assert!(f.calls.borrow().is_empty());
}

// --- the keeper standing down --------------------------------------------------

fn keeper_dir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("gamescale-keeper-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn keep(run: &Path, id: &str) -> Duration {
    let f = Fake::new(reply(vec![monitor("eDP-1")], vec![lm("eDP-1")]));
    let start = Instant::now();
    watch_with(&f, 1.0, run, id, Duration::from_millis(100));
    start.elapsed()
}

#[test]
fn keeper_stands_down() {
    let d = keeper_dir("down");
    let run = d.join("run");
    std::fs::write(&run, "4242-77\n").unwrap();
    let r2 = run.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        std::fs::remove_file(r2).unwrap();
    });
    let took = keep(&run, "4242-77");
    assert!(
        took >= Duration::from_millis(500) && took < Duration::from_secs(2),
        "{took:?}"
    );

    std::fs::write(&run, "someone-else\n").unwrap();
    assert!(keep(&run, "4242-77") < Duration::from_millis(400));
    std::fs::remove_file(&run).unwrap();

    std::fs::write(d.join("target"), "4242-77\n").unwrap();
    std::os::unix::fs::symlink(d.join("target"), &run).unwrap();
    assert!(keep(&run, "4242-77") < Duration::from_millis(400));
    std::fs::remove_file(&run).unwrap();

    let c = std::ffi::CString::new(run.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    assert!(keep(&run, "4242-77") < Duration::from_millis(400));
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn keeper_reasserts_after_a_signal() {
    struct Moved {
        inner: Fake,
        tx: RefCell<Option<mpsc::Sender<()>>>,
        rx: RefCell<Option<mpsc::Receiver<()>>>,
    }
    impl Bus for Moved {
        fn current_state(&self) -> Result<CurrentState, String> {
            self.inner.current_state()
        }
        fn apply_config(
            &self,
            s: u32,
            m: u32,
            l: &[LogicalConfig],
            lm: Option<u32>,
        ) -> Result<(), String> {
            self.inner.apply_config(s, m, l, lm)
        }
        fn monitors_changed(&self) -> Option<mpsc::Receiver<()>> {
            self.rx.borrow_mut().take()
        }
    }
    let (tx, rx) = mpsc::channel();
    let bus = Moved {
        inner: Fake::new(reply(
            vec![monitor("eDP-1")],
            vec![logical(&["eDP-1"], 2.0, 0, true, 0, 0)],
        )),
        tx: RefCell::new(Some(tx)),
        rx: RefCell::new(Some(rx)),
    };
    let d = keeper_dir("signal");
    let run = d.join("run");
    std::fs::write(&run, "7\n").unwrap();
    let tx = bus.tx.borrow_mut().take().unwrap();
    let r2 = run.clone();
    std::thread::spawn(move || {
        tx.send(()).unwrap();
        tx.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(600));
        std::fs::remove_file(r2).unwrap();
    });
    watch_with(&bus, 1.0, &run, "7", Duration::from_millis(100));
    // Two signals inside the settle window: one re-assert, not two.
    assert_eq!(bus.inner.methods(), [VERIFY, TEMPORARY]);
    std::fs::remove_dir_all(&d).unwrap();
}
