//! Sessions: a table whose fixed frames are sent depending on what the device last said.
//! The device here behaves like the iConsole+ treadmill consoles in two real JTX logs: slow to take a start, locked
//! and silent after a stop until the next hello, its speed field still 1.0 km/h when the run is over.
//! What matters most: a moving belt is never reset, and a device that is something else gets the hello and no more.

use ofp_core::{Advertisement, Core, DiscoveredCharacteristic, Message};
use serde_json::{json, Value};

const HELLO: &str = "f0a0010192";
const HELLO_IDS: &str = "f0a001d364";
const RESET: &str = "f0a501d3046d";
const MODE: &str = "f0a301d30115010251015123";
const TARGETS: &str = "f0a401d3010101010101010101010173";
const UNLOCK: &str = "f0af01d30275";
const POLL: &str = "f0a201d366";
const CONFIRM: &str = "f0a501d3026b";
const IDLE: &str = "f0b201d3010101010101010101010101010285";
const COUNTDOWN: &str = "f0b201d3010101010101010101010103020288";
const RUN_12: &str = "f0b201d3060101010101010102150d030403b1";
const RUN_12_HR77: &str = "f0b201d3120101020104014e02150d0304030e";
const ENDED: &str = "f0b201d30801010101010101010b0102010297";
const LOCKED: &str = "f0bf01d30386";
const HELLO_OK: &str = "f0b001d374";
const NOT_YET: &str = "f0b501d3047d";
const TAKEN: &str = "f0b501d3027b";
const ISSC: [&str; 3] =
    ["49535343-fe7d-4ae5-8fa9-9fafd205e455", "49535343-1e4d-4bd9-ba61-23c647249616", "49535343-8841-43f4-a8d4-ecbe34729bb3"];

fn bytes(h: &str) -> Vec<u8> {
    (0..h.len()).step_by(2).map(|i| u8::from_str_radix(&h[i..i + 2], 16).unwrap()).collect()
}
fn frame(h: &str) -> Value {
    json!(bytes(h))
}

/// The table in the bundle's own form. Expressions are filled in from text by `expr` so the test does not depend on how
/// they are stored.
fn bundle() -> String {
    if real() {
        // the registry's own table in the place of the one below
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../registry");
        let whole: Value = serde_json::from_str(&ofp_registry::registry::load(&dir).unwrap().bundle_json()).unwrap();
        let mut table = whole["tables"].as_array().unwrap().iter().find(|t| t["id"] == "iconsole-treadmill").unwrap().clone();
        table["id"] = json!("console");
        let mut b: Value = serde_json::from_str(&made_up_bundle()).unwrap();
        b["tables"][0] = table;
        return b.to_string();
    }
    made_up_bundle()
}

/// These tests run twice: here on the table below, and in session_iconsole.rs on the one apps get.
fn real() -> bool {
    module_path!().contains("::real")
}

fn made_up_bundle() -> String {
    let e = |src: &str| serde_json::to_value(ofp_registry_expr(src)).unwrap();
    let field = |id: u32, key: &str, max: f64, decimals: u8| json!({ "id": id, "key": key, "name": key, "unit": "", "type": "decimal", "decimals": decimals, "min": 0.0, "max": max, "kind": "instantaneous", "tier": "experimental" });
    let link = |service: &str, notify: &str, write: &str, with_response: bool| json!({ "service": service, "notify": notify, "write": write, "with_response": with_response });
    json!({
        "version": 1,
        "fields": [field(1, "speed", 60.0, 1), field(2, "incline", 40.0, 1), field(3, "heart_rate", 250.0, 0)],
        "tables": [{
            "id": "console", "name": "Console treadmill", "reader": "session", "version": 1,
            "match": [{ "name_prefix": "iConsole+" }, { "name_prefix": "i-Console+" }],
            "stale_after_ms": 5000,
            "only_when": e("u8[1] == 0xb2"),
            "fields": [
                { "field": "speed", "value": e("((u8[12] - 1) * 100 + (u8[13] - 1)) / 10 * (u8[15] != 4) * (1 - (u8[15] == 2) * (u8[16] == 1))") },
                { "field": "incline", "value": e("u8[14] - 1") },
                { "field": "heart_rate", "value": e("(u8[10] - 1) * 100 + (u8[11] - 1)") }
            ],
            "session": {
                "links": [link("fff0", "fff1", "fff2", false), link(ISSC[0], ISSC[1], ISSC[2], true)],
                "unless": ["2acd", "2ad2", "2ad1", "2a63", "2a5b"],
                "framing": { "start": 0xf0, "lengths": { "176": 5, "177": 10, "178": 19, "179": 12, "180": 16, "181": 6, "188": 8, "190": 6, "191": 6 }, "checksum": "sum8" },
                "identify": { "send": frame(HELLO), "expect": frame(HELLO_OK), "tries": 3, "wait_ms": 1000 },
                "status": { "when": e("u8[1] == 0xb2"), "poll": frame(POLL), "every_ms": 500 },
                "states": {
                    "stopped": e("(u8[15] == 1) * (u8[12] == 1) * (u8[13] == 1) + (u8[15] == 2) * (u8[16] == 1)"),
                    "countdown": e("(u8[15] == 3) * (u8[16] == 2)")
                },
                "setup": {
                    "steps": [
                        { "send": frame(HELLO_IDS), "wait_ms": 1000 },
                        { "send": frame(RESET), "while": "stopped", "wait_ms": 500 },
                        { "send": frame(MODE), "while": "stopped", "wait_ms": 500 },
                        { "send": frame(TARGETS), "while": "stopped", "wait_ms": 500 }
                    ],
                    "again_when": e("(u8[1] == 0xbf) * (u8[4] == 3)"),
                    "again_after_ms": 1000, "silent_polls": 6, "retry_ms": 2000, "tries": 3
                },
                "respond": [
                    { "send": frame(UNLOCK), "on": "setup", "until": e("(u8[1] == 0xbf) * (u8[4] == 2)"), "every_ms": 2000, "max": 6 },
                    { "send": frame(CONFIRM), "on": { "from": "stopped", "to": "countdown" }, "while": "countdown",
                      "until": e("(u8[1] == 0xb5) * (u8[4] == 2)"), "every_ms": 1000, "max": 10 }
                ]
            }
        }, {
            "id": "hr", "name": "Heart rate", "reader": "notify", "version": 1, "match": [{ "service": "180d" }],
            "notify": { "service": "180d", "characteristic": "2a37" }, "stale_after_ms": 5000,
            "fields": [{ "field": "heart_rate", "value": e("u8[1]") }]
        }]
    })
    .to_string()
}

/// The registry's own expression parser: the text form a table is written in.
fn ofp_registry_expr(src: &str) -> ofp_core::Expr {
    ofp_registry::exprparse::parse(src).unwrap()
}

struct Rig {
    core: Core,
    now: u64,
    status: &'static str,
    silent: bool,
    no_status: bool,
    hang: bool,
    /// The next write of this frame fails: the device never gets it.
    fail: Option<&'static str>,
    hello: Option<&'static str>,
    confirms: usize,
    writes: Vec<String>,
    with_response: Vec<bool>,
    replies: Vec<(u64, String)>,
    messages: Vec<Message>,
}

fn chars(list: &[(&str, &str)]) -> Vec<DiscoveredCharacteristic> {
    list.iter().map(|(s, c)| DiscoveredCharacteristic { service: s.to_string(), characteristic: c.to_string() }).collect()
}
fn fff0() -> Vec<DiscoveredCharacteristic> {
    chars(&[("fff0", "fff1"), ("fff0", "fff2")])
}

impl Rig {
    fn new() -> Rig {
        Rig { core: Core::new(&bundle()).unwrap(), now: 1_000_000, status: IDLE, silent: false, no_status: false, hang: false, fail: None, hello: Some(HELLO_OK), confirms: 0, writes: vec![], with_response: vec![], replies: vec![], messages: vec![] }
    }
    /// The app connected by itself and looked at what is on the device: does OFP read it?
    fn offer(&mut self, name: &str, found: &[DiscoveredCharacteristic]) -> bool {
        let m = self.core.on_discovered("dev", name, found, self.now);
        let taken = m.iter().any(|m| matches!(m, Message::Connect { .. }));
        self.messages.extend(m);
        if taken {
            self.core.on_connected("dev", self.now);
        }
        taken
    }
    fn notify(&mut self, h: &str) {
        let m = self.core.on_notification("dev", "fff1", &bytes(h), self.now);
        self.take(m);
    }
    fn take(&mut self, list: Vec<Message>) {
        for m in list {
            if let Message::Write { write, .. } = &m {
                self.writes.push(write.data.clone());
                self.with_response.push(write.with_response);
                let h = write.data.clone();
                if self.fail == Some(h.as_str()) {
                    self.fail = None;
                    self.core.on_written("dev", &write.characteristic, false, self.now);
                    self.messages.push(m);
                    continue;
                }
                self.console(&h);
                if !self.hang {
                    self.core.on_written("dev", &write.characteristic, true, self.now);
                }
            }
            self.messages.push(m);
        }
    }
    fn console(&mut self, h: &str) {
        if h == HELLO_IDS && self.hello.is_some() {
            self.silent = false;
        }
        if self.silent {
            return;
        }
        let answer = match h {
            HELLO => self.hello,
            HELLO_IDS => Some(HELLO_OK),
            RESET => Some(NOT_YET),
            MODE => Some("f0b301d301150101b5015196"),
            TARGETS => Some("f0b401d3010101010101010101010183"),
            UNLOCK => Some("f0bf01d30285"),
            POLL if !self.no_status => Some(self.status),
            CONFIRM => {
                self.confirms += 1;
                Some(if self.confirms >= 3 { TAKEN } else { NOT_YET })
            }
            _ => None,
        };
        if let Some(a) = answer {
            self.replies.push((self.now + 20, a.to_string()));
        }
    }
    fn wait(&mut self, ms: u64) {
        let end = self.now + ms;
        while self.now < end {
            self.now += 20;
            let now = self.now;
            let due: Vec<String> = self.replies.iter().filter(|(t, _)| *t <= now).map(|(_, h)| h.clone()).collect();
            self.replies.retain(|(t, _)| *t > now);
            for h in due {
                self.notify(&h);
            }
            if self.now % 100 == 0 {
                let m = self.core.tick(self.now);
                self.take(m);
            }
        }
    }
    fn ready() -> Rig {
        let mut r = Rig::new();
        assert!(r.offer("iConsole+0320", &fff0()));
        r.wait(6000);
        r
    }
    fn running() -> Rig {
        let mut r = Rig::ready();
        r.status = COUNTDOWN;
        r.wait(4000);
        r.status = RUN_12;
        r.wait(1500);
        assert_eq!(r.value("speed"), Some(12.0));
        r
    }
    fn value(&self, key: &str) -> Option<f64> {
        self.messages.iter().rev().find_map(|m| match m {
            Message::Values { fields, .. } => fields.get(key).and_then(Value::as_f64),
            _ => None,
        })
    }
    fn since(&self, n: usize) -> Vec<&str> {
        self.writes[n..].iter().map(String::as_str).filter(|h| *h != POLL).collect()
    }
    fn count(&self, h: &str) -> usize {
        self.writes.iter().filter(|w| *w == h).count()
    }
    fn left_alone(&self) -> bool {
        self.messages.iter().any(|m| matches!(m, Message::NotThisDevice { .. }))
    }
}

const FULL_SETUP: [&str; 5] = [HELLO_IDS, RESET, MODE, TARGETS, UNLOCK];

#[test]
fn an_idle_console_is_identified_then_set_up_then_read() {
    let r = Rig::ready();
    assert_eq!(r.writes[..2], [HELLO, POLL], "the belt's own word comes before anything else goes out");
    assert_eq!(r.since(1), FULL_SETUP);
    assert!(r.messages.iter().any(|m| matches!(m, Message::SourceAppeared { table, .. } if table == "console")));
    assert_eq!(r.value("speed"), Some(0.0));
    assert!(r.with_response.iter().all(|w| !w));
}

#[test]
fn reads_speed_incline_and_heart_rate_also_in_pieces_and_behind_a_broken_frame() {
    let mut r = Rig::ready();
    r.no_status = true;
    r.notify(&RUN_12[..14]);
    r.notify(&RUN_12_HR77[..10]);
    r.notify(&RUN_12_HR77[10..]);
    assert_eq!((r.value("speed"), r.value("incline"), r.value("heart_rate")), (Some(12.0), Some(12.0), Some(77.0)));
    let n = r.messages.len();
    r.notify("f0b201d3060101010101010102150d030403b2"); // wrong checksum
    assert_eq!(r.messages.len(), n);
}

#[test]
fn the_other_service_layout_is_used_when_that_is_what_the_device_has() {
    let mut r = Rig::new();
    assert!(r.offer("i-Console+1", &chars(&[(ISSC[0], ISSC[1]), (ISSC[0], ISSC[2])])));
    assert!(r.messages.iter().any(|m| matches!(m, Message::Connect { subscribe, .. } if subscribe.len() == 1 && subscribe[0].characteristic == ISSC[1])));
    r.wait(500);
    assert_eq!(r.writes, [HELLO]);
    assert!(r.with_response[0]);
}

#[test]
fn a_device_with_data_the_app_reads_itself_or_another_name_is_never_written_to() {
    for extra in ["2acd", "2ad2", "2a63"] {
        let mut r = Rig::new();
        let mut found = fff0();
        found.extend(chars(&[("1826", extra)]));
        assert!(!r.offer("iConsole+0042", &found));
        r.wait(3000);
        assert!(r.writes.is_empty());
    }
    let mut r = Rig::new();
    assert!(!r.offer("SportPlus", &fff0()));
    assert!(!r.offer("iConsole+0042", &chars(&[("180d", "2a37")])));
}

#[test]
fn a_bike_gets_the_hello_and_nothing_else() {
    let mut r = Rig::new();
    r.hello = Some("f0b00101a2"); // meter 00
    assert!(r.offer("iConsole+0075", &fff0()));
    r.wait(8000);
    assert_eq!(r.writes, [HELLO]);
    assert!(r.left_alone());
    assert!(!r.messages.iter().any(|m| matches!(m, Message::SourceAppeared { .. } | Message::Values { .. })));
}

#[test]
fn no_answer_to_the_hello_is_three_tries_and_then_left_alone() {
    let mut r = Rig::new();
    r.hello = None;
    r.offer("iConsole+0075", &fff0());
    r.wait(8000);
    assert_eq!(r.writes, [HELLO, HELLO, HELLO]);
    assert!(r.left_alone());
}

#[test]
fn a_belt_that_moves_or_says_nothing_when_we_connect_is_not_reset() {
    for no_status in [false, true] {
        let mut r = Rig::new();
        r.status = RUN_12;
        r.no_status = no_status;
        r.offer("iConsole+0320", &fff0());
        r.wait(8000);
        for h in [RESET, MODE, TARGETS] {
            assert_eq!(r.count(h), 0);
        }
        assert!(r.count(UNLOCK) >= 1, "the unlock keeps the console's own Stop button working");
    }
}

#[test]
fn a_start_is_confirmed_only_after_the_runners_own_press_until_it_is_taken() {
    let mut r = Rig::ready();
    r.wait(5000);
    assert_eq!(r.count(CONFIRM), 0);
    r.status = COUNTDOWN;
    r.wait(4500);
    assert_eq!(r.count(CONFIRM), 3);
    r.status = RUN_12;
    r.wait(5000);
    assert_eq!(r.count(CONFIRM), 3);
}

#[test]
fn a_countdown_that_is_over_before_the_confirmation_goes_out_gets_none() {
    let mut r = Rig::ready();
    r.no_status = true;
    r.notify(COUNTDOWN);
    r.notify(IDLE);
    r.wait(3000);
    assert_eq!(r.count(CONFIRM), 0);
}

#[test]
fn after_a_run_the_locked_and_silent_console_is_set_up_again() {
    let mut r = Rig::running();
    r.status = ENDED;
    r.wait(1000);
    assert_eq!(r.value("speed"), Some(0.0), "whatever its speed field says");
    let n = r.writes.len();
    r.silent = true;
    for _ in 0..3 {
        r.notify(LOCKED);
        r.wait(300);
    }
    r.status = IDLE;
    r.wait(7000);
    assert_eq!(r.since(n), FULL_SETUP, "said three times is one setup");
}

#[test]
fn slowing_down_still_has_a_speed_and_is_not_stopped_a_paused_run_reads_zero_and_is_not_stopped_either() {
    let mut r = Rig::running();
    let n = r.writes.len();
    r.no_status = true;
    r.notify("f0b201d30801010101010101010b010204039b"); // slowing: 1.0 km/h, state 1, warm-up 3
    assert_eq!(r.value("speed"), Some(1.0));
    r.notify(LOCKED);
    r.wait(2000);
    r.notify("f0b201d30801010101010101010b010401039a");
    assert_eq!(r.value("speed"), Some(0.0));
    r.notify(LOCKED);
    r.wait(2000);
    assert!(r.since(n).iter().all(|h| *h == UNLOCK));
}

#[test]
fn silence_alone_is_enough_after_an_ended_run_but_not_while_the_belt_moves() {
    let mut r = Rig::running();
    let n = r.writes.len();
    r.silent = true;
    r.wait(9000);
    assert!(r.since(n).is_empty(), "moving: nothing but polls");
    let mut r = Rig::running();
    r.status = ENDED;
    r.wait(1000);
    let n = r.writes.len();
    r.silent = true;
    r.wait(9000);
    assert_eq!(r.since(n), FULL_SETUP);
}

#[test]
fn woken_with_the_belt_moving_after_all_it_is_not_reset() {
    let mut r = Rig::running();
    r.status = ENDED;
    r.wait(1000);
    let n = r.writes.len();
    r.silent = true;
    r.notify(LOCKED);
    r.status = RUN_12;
    r.wait(7000);
    let sent = r.since(n);
    assert!(sent.contains(&HELLO_IDS));
    for h in [RESET, MODE, TARGETS] {
        assert!(!sent.contains(&h));
    }
}

#[test]
fn a_console_that_never_wakes_gets_three_hellos_and_no_more() {
    let mut r = Rig::running();
    r.status = ENDED;
    r.wait(1000);
    let n = r.writes.len();
    r.silent = true;
    r.hello = None;
    r.notify(LOCKED);
    r.wait(20_000);
    let sent = r.since(n);
    assert_eq!(sent.iter().filter(|h| **h == HELLO_IDS).count(), 3);
    assert!([RESET, MODE, TARGETS].iter().all(|h| !sent.contains(h)));
}

#[test]
fn one_write_at_a_time_a_write_that_hangs_stops_all_writing() {
    let mut r = Rig::ready();
    r.hang = true;
    r.wait(1000);
    let n = r.writes.len();
    r.wait(10_000);
    assert_eq!(r.writes.len(), n);
}

#[test]
fn a_dropped_link_ends_the_session_and_reads_zero() {
    let mut r = Rig::running();
    let m = r.core.on_disconnected("dev", r.now);
    r.take(m);
    assert_eq!(r.value("speed"), Some(0.0));
    let n = r.writes.len();
    r.wait(5000);
    assert_eq!(r.writes.len(), n);
}

#[test]
fn a_session_never_writes_to_a_control_point_and_stays_within_the_limits() {
    let refused = |change: &dyn Fn(&mut Value)| {
        let mut b: Value = serde_json::from_str(&bundle()).unwrap();
        change(&mut b["tables"][0]["session"]);
        Core::new(&b.to_string()).err().unwrap_or_default()
    };
    assert!(refused(&|s| s["links"][0]["write"] = json!("2ad9")).contains("control point"));
    assert!(refused(&|s| s["status"]["every_ms"] = json!(100)).contains("at least 200"));
    assert!(refused(&|s| s["setup"]["steps"][0]["send"] = json!(vec![0; 65])).contains("frames"));
    assert!(refused(&|s| s["setup"]["steps"][1]["while"] = json!("flying")).contains("state"));
}

// What the review of 2026-12-29 found.

fn advert<'a>(id: &'a str, services: &'a [String], now_ms: u64) -> Advertisement<'a> {
    Advertisement { device_id: id, name: Some("iConsole+0320"), rssi: Some(-50), manufacturer_data: &[], services, now_ms }
}
fn altered(change: &dyn Fn(&mut Value)) -> Result<Core, String> {
    let mut b: Value = serde_json::from_str(&bundle()).unwrap();
    change(&mut b["tables"][0]["session"]);
    Core::new(&b.to_string())
}

#[test]
fn a_reset_never_goes_out_on_an_old_status_when_the_console_stops_answering() {
    let mut r = Rig::new();
    r.offer("iConsole+0320", &fff0());
    while r.value("speed").is_none() {
        r.wait(20); // the first status: stopped
    }
    r.silent = true;
    r.hello = None;
    r.wait(10_000);
    for h in [RESET, MODE, TARGETS] {
        assert_eq!(r.count(h), 0);
    }
}

#[test]
fn a_start_pressed_halfway_the_setup_ends_it_there() {
    let mut r = Rig::new();
    r.offer("iConsole+0320", &fff0());
    while r.count(RESET) == 0 {
        r.wait(20);
    }
    r.status = COUNTDOWN;
    r.wait(2000);
    r.status = RUN_12;
    r.wait(4000);
    assert_eq!((r.count(RESET), r.count(MODE), r.count(TARGETS)), (1, 0, 0));
}

#[test]
fn a_console_that_keeps_saying_locked_while_the_belt_moves_is_not_flooded() {
    let mut r = Rig::running();
    let n = r.writes.len();
    for _ in 0..50 {
        r.notify(LOCKED);
        r.wait(100);
    }
    let sent = r.since(n);
    assert!((1..=4).contains(&sent.len()), "one every 2 s at most: {sent:?}");
}

#[test]
fn a_console_that_keeps_saying_locked_is_set_up_all_the_same() {
    let mut r = Rig::running();
    r.status = ENDED;
    r.wait(1000);
    let n = r.writes.len();
    for _ in 0..12 {
        if !r.since(n).contains(&HELLO_IDS) {
            r.notify(LOCKED);
        }
        r.wait(900);
    }
    assert_eq!(r.since(n), FULL_SETUP);
}

#[test]
fn a_lost_console_is_let_go_so_the_app_can_offer_it_again() {
    let mut r = Rig::ready();
    r.core.settings_mut().lost_after_ms = 60_000;
    r.silent = true;
    r.hello = None;
    r.wait(70_000);
    let at = |f: &dyn Fn(&Message) -> bool| r.messages.iter().position(f);
    assert!(at(&|m| matches!(m, Message::SourceLost { .. })).is_some());
    assert!(at(&|m| matches!(m, Message::Disconnect { device_id, .. } if device_id == "dev")).is_some());
    let n = r.writes.len();
    r.wait(5000);
    assert_eq!(r.writes.len(), n);
    let m = r.core.on_disconnected("dev", r.now);
    r.take(m);
    (r.silent, r.hello, r.status) = (false, Some(HELLO_OK), RUN_12);
    assert!(r.offer("iConsole+0320", &fff0()));
    r.wait(3000);
    assert!(r.core.is_in_use("console:dev"));
    assert_eq!(r.value("speed"), Some(12.0), "and it is not lost again at once");
}

#[test]
fn picked_or_released_while_a_new_link_is_being_identified() {
    let again = || {
        let mut r = Rig::ready();
        let m = r.core.on_disconnected("dev", r.now);
        r.take(m);
        r.core.release_source("console:dev");
        assert!(r.offer("iConsole+0320", &fff0()));
        r
    };
    // picked: the link is already there, nobody has to connect
    let mut r = again();
    let m = r.core.use_source("console:dev", r.now).unwrap();
    assert!(!m.iter().any(|m| matches!(m, Message::Connect { .. })));
    // released with the hello under way: its answer does not bring it back
    let mut r = again();
    let n = r.writes.len();
    while r.writes.len() == n {
        r.wait(20);
    }
    r.core.release_source("console:dev");
    r.wait(4000);
    assert!(!r.core.is_in_use("console:dev"));
    assert_eq!(r.writes[n..], [HELLO]);
}

#[test]
fn a_step_whose_write_failed_is_done_again() {
    let mut r = Rig::new();
    r.fail = Some(RESET);
    r.offer("iConsole+0320", &fff0());
    r.wait(12_000);
    assert_eq!(r.count(RESET), 2);
    let sent = r.since(0);
    assert_eq!(sent[sent.len() - 4..], FULL_SETUP[1..], "the whole setup in the end");
}

#[test]
fn another_source_on_the_same_device_is_still_subscribed_when_picked() {
    let mut r = Rig::new();
    let services = [String::from("180d")];
    r.core.on_advertisement(&advert("dev", &services, r.now));
    r.offer("iConsole+0320", &fff0());
    r.wait(3000);
    let m = r.core.use_source("hr:dev", r.now).unwrap();
    assert!(m.iter().any(|m| matches!(m, Message::Connect { subscribe, .. } if subscribe[0].characteristic == "2a37")));
}

#[test]
fn with_no_room_for_another_source_the_link_is_not_kept_in_silence() {
    let mut r = Rig::new();
    let services = [String::from("180d")];
    for i in 0..200 {
        r.core.on_advertisement(&advert(&format!("d{i}"), &services, r.now));
    }
    if r.offer("iConsole+0320", &fff0()) {
        r.wait(3000);
        assert!(r.left_alone());
    }
}

#[test]
fn a_rule_on_a_change_goes_by_the_change_not_by_two_states_being_true() {
    assert!(altered(&|s| s["respond"][1]["on"] = json!({ "from": "countdown", "to": "countdown" })).is_err());
    let mut r = Rig::new();
    r.core = altered(&|s| {
        s["states"]["stopped"] = serde_json::to_value(ofp_registry_expr("u8[0] == 0xf0")).unwrap();
        s["respond"][1]["max"] = json!(1);
    })
    .unwrap();
    r.offer("iConsole+0320", &fff0());
    r.wait(6000);
    r.status = COUNTDOWN;
    r.wait(8000);
    assert_eq!(r.count(CONFIRM), 1);
}

// What the second review found.

#[test]
fn a_status_from_before_the_phone_put_the_app_to_sleep_is_not_acted_on() {
    let mut r = Rig::new();
    r.offer("iConsole+0320", &fff0());
    while r.count(HELLO_IDS) == 0 {
        r.wait(20);
    }
    let n = r.messages.iter().filter(|m| matches!(m, Message::Values { .. })).count();
    while r.messages.iter().filter(|m| matches!(m, Message::Values { .. })).count() == n {
        r.wait(20); // stopped, and the reset would be next
    }
    assert_eq!(r.count(RESET), 0);
    r.now += 60_000;
    r.status = RUN_12; // started meanwhile
    r.wait(5000);
    assert_eq!((r.count(RESET), r.count(MODE), r.count(TARGETS)), (0, 0, 0));
}

#[test]
fn nothing_can_be_repeated_without_a_pause() {
    for at in ["/setup/again_after_ms", "/setup/retry_ms", "/identify/wait_ms"] {
        assert!(altered(&|s| *s.pointer_mut(at).unwrap() = json!(0)).is_err(), "{at}");
    }
}

#[test]
fn a_silent_console_is_woken_also_when_its_last_state_was_forgotten() {
    let mut r = Rig::running();
    r.status = ENDED;
    r.wait(1000);
    r.hang = true;
    r.silent = true;
    r.wait(3000);
    r.core.on_written("dev", "fff2", true, r.now);
    r.hang = false;
    r.status = IDLE;
    let n = r.writes.len();
    r.wait(15_000);
    assert_eq!(r.since(n), FULL_SETUP);
}

#[test]
fn a_console_that_speaks_up_after_all_tries_is_set_up() {
    let mut r = Rig::running();
    r.status = ENDED;
    r.wait(1000);
    r.silent = true;
    r.hello = None;
    r.notify(LOCKED);
    r.wait(30_000);
    let n = r.writes.len();
    r.hello = Some(HELLO_OK);
    r.status = IDLE;
    r.notify(LOCKED);
    r.wait(6000);
    assert_eq!(r.since(n), FULL_SETUP);
}

#[test]
fn a_known_console_that_does_not_answer_on_a_new_link_is_no_longer_in_use() {
    let mut r = Rig::ready();
    let m = r.core.on_disconnected("dev", r.now);
    r.take(m);
    r.hello = None;
    assert!(r.offer("iConsole+0320", &fff0()));
    r.wait(6000);
    assert!(r.left_alone());
    assert!(!r.core.is_in_use("console:dev"));
    assert!(r.messages.iter().any(|m| matches!(m, Message::SourceLost { .. })));
    assert!(r.core.use_source("console:dev", r.now).is_err());
}

#[test]
fn the_start_of_a_message_that_was_cut_off_does_not_swallow_the_answer_to_the_hello() {
    let mut r = Rig::new();
    r.offer("iConsole+0320", &fff0());
    r.notify("f0b201");
    r.wait(6000);
    assert!(!r.left_alone());
    assert_eq!(r.value("speed"), Some(0.0));
}

#[test]
fn released_before_it_was_ever_identified_the_link_is_let_go() {
    let mut r = Rig::new();
    r.offer("iConsole+0320", &fff0());
    let m = r.core.release_source("console:dev");
    assert!(m.iter().any(|m| matches!(m, Message::Disconnect { device_id, .. } if device_id == "dev")));
    r.wait(3000);
    assert!(r.writes.is_empty());
    r.core.on_disconnected("dev", r.now);
    assert!(r.offer("iConsole+0320", &fff0()), "and it can be offered again");
}

#[test]
fn another_polled_source_on_the_same_device_neither_waits_nor_counts_for_the_session() {
    let mut b: Value = serde_json::from_str(&bundle()).unwrap();
    b["tables"][1]["poll"] = json!({ "service": "180d", "characteristic": "fff9", "frames": [[1, 2]], "every_ms": 500 });
    let mut core = Core::new(&b.to_string()).unwrap();
    let services = [String::from("180d")];
    core.on_advertisement(&advert("dev", &services, 0));
    core.use_source("hr:dev", 0).unwrap();
    assert_eq!(core.on_discovered("dev", "iConsole+0320", &fff0(), 0).len(), 1);
    core.on_connected("dev", 0);
    let (mut own, mut other) = (0, 0);
    for t in (100..6000).step_by(100) {
        let sent: Vec<String> = core.tick(t).into_iter().filter_map(|m| if let Message::Write { write, .. } = m { Some(write.characteristic) } else { None }).collect();
        for c in sent {
            if c == "fff9" {
                other += 1;
                core.on_written("dev", "fff9", true, t);
            } else {
                own += 1; // the host is still busy with this one
            }
        }
    }
    assert_eq!(own, 1);
    assert!(other > 5, "{other}");
}

#[test]
fn a_poll_too_slow_to_ever_know_the_state_is_refused() {
    assert!(altered(&|s| s["status"]["every_ms"] = json!(1000)).is_ok());
    assert!(altered(&|s| s["status"]["every_ms"] = json!(1500)).is_err());
}

// What the third review found.

#[test]
fn stopped_and_locked_while_the_phone_slept_it_is_woken() {
    let mut r = Rig::running();
    r.now += 20_000; // no ticks, no messages
    r.replies.clear();
    r.silent = true;
    r.status = IDLE;
    let n = r.writes.len();
    r.wait(12_000);
    assert_eq!(r.since(n), FULL_SETUP);
}

#[test]
fn locked_and_silent_without_a_last_status_it_is_woken() {
    let mut r = Rig::running();
    let n = r.writes.len();
    r.silent = true;
    r.status = IDLE;
    r.notify(LOCKED);
    r.wait(12_000);
    let sent = r.since(n);
    assert_eq!(sent[sent.len() - 5..], FULL_SETUP);
}

#[test]
fn picked_again_after_the_link_dropped_it_says_that_there_is_no_link() {
    let mut r = Rig::running();
    let m = r.core.on_disconnected("dev", r.now);
    r.take(m);
    assert!(r.core.is_in_use("console:dev"));
    assert!(r.core.use_source("console:dev", r.now).is_err());
}

#[test]
fn a_known_console_released_while_its_new_link_is_identified_is_let_go() {
    let mut r = Rig::ready();
    let m = r.core.on_disconnected("dev", r.now);
    r.take(m);
    r.core.release_source("console:dev");
    assert!(r.offer("iConsole+0320", &fff0()));
    let m = r.core.release_source("console:dev");
    assert!(m.iter().any(|m| matches!(m, Message::Disconnect { device_id, .. } if device_id == "dev")));
}

#[test]
fn a_first_write_that_never_ends_is_given_up() {
    let mut r = Rig::new();
    r.hang = true;
    r.hello = None;
    r.offer("iConsole+0320", &fff0());
    r.wait(30_000);
    assert_eq!(r.writes, [HELLO]);
    assert!(r.left_alone());
}

#[test]
fn a_belt_that_already_runs_gets_no_start_confirmation_when_the_countdown_was_missed() {
    let mut r = Rig::ready();
    r.status = RUN_12;
    r.wait(5000);
    assert_eq!(r.value("speed"), Some(12.0));
    assert_eq!(r.count(CONFIRM), 0);
}
