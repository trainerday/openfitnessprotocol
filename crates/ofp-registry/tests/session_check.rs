//! A session table has to be able to prove itself like any other: `ofp check` with vectors and a recording.
//! A recording holds what the device said, not what it was asked: it is read as a link that was already identified.

use ofp_registry::check::{check_lines, run};
use ofp_registry::registry;
use std::path::{Path, PathBuf};

const TABLE: &str = r#"
id: test-console
name: Test console
reader: session
version: 1
status: experimental
provenance: made up for this test
verified_on: [test]
match:
  - name_prefix: TestConsole
stale_after_ms: 5000
only_when: u8[1] == 0xb2
session:
  links:
    - { service: fff0, notify: fff1, write: fff2 }
  framing: { start: 0xf0, lengths: { 0xb0: 5, 0xb2: 5 }, checksum: sum8 }
  identify: { send: "f0 a0 01 01 92", expect: "f0 b0 01 d3 74", tries: 3, wait_ms: 1000 }
  status: { when: "u8[1] == 0xb2", poll: "f0 a2 01 d3 66", every_ms: 500 }
  states: { stopped: "u8[2] == 0" }
  setup:
    steps:
      - { send: "f0 a5 01 d3 04 6d", while: stopped, wait_ms: 500 }
    again_when: u8[1] == 0xbf
    again_after_ms: 1000
    silent_polls: 6
    retry_ms: 2000
    tries: 3
fields:
  speed: u8[2] / 10
  heart_rate: u8[3]
"#;
// f0 b2 <speed> <heart rate> <checksum>
const VECTORS: &str = r#"
- name: running
  device_name: TestConsole 1
  notification: "f0 b2 78 4d 67"
  expect:
    source_id: "test-console:vector"
    fields: { speed: 12, heart_rate: 77 }
- name: a wrong checksum
  device_name: TestConsole 1
  notification: "f0 b2 78 4d 68"
  expect: none
"#;

fn registry_with(table: &str, vectors: &str) -> PathBuf {
    static CALL: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let call = CALL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../registry");
    let dir = std::env::temp_dir().join(format!("ofp-session-check-{}-{call}", std::process::id()));
    for sub in ["fields", "tables"] {
        std::fs::create_dir_all(dir.join(sub)).unwrap();
        for e in std::fs::read_dir(from.join(sub)).unwrap() {
            let p = e.unwrap().path();
            std::fs::copy(&p, dir.join(sub).join(p.file_name().unwrap())).unwrap();
        }
    }
    std::fs::copy(from.join("fields.lock.json"), dir.join("fields.lock.json")).ok();
    std::fs::write(dir.join("tables/test-console.yaml"), table).unwrap();
    std::fs::write(dir.join("tables/test-console.vectors.yaml"), vectors).unwrap();
    dir
}

#[test]
fn vectors_prove_a_session_table_and_it_reaches_the_apps() {
    let dir = registry_with(TABLE, VECTORS);
    let errors = run(&dir, false).errors;
    let reg = registry::load(&dir).unwrap();
    let in_bundle = reg.bundle.tables.iter().any(|t| t.id == "test-console") && !reg.drafts.contains("test-console");
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(errors.is_empty(), "{errors:#?}");
    assert!(in_bundle);
}

#[test]
fn a_wrong_vector_fails() {
    let dir = registry_with(TABLE, &VECTORS.replace("speed: 12", "speed: 13"));
    let errors = run(&dir, false).errors;
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(errors.iter().any(|e| e.contains("speed is 12, expected 13")), "{errors:#?}");
}

#[test]
fn a_recording_is_decoded_and_held_to_the_riders_notes() {
    let dir = registry_with(TABLE, VECTORS);
    let reg = registry::load(&dir).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    let capture = |noted: u32| {
        let text = format!(
            r#"{{"type":"header","format":"ofp-capture","version":1,"tool":"test","host":"test","started":"2026-01-01T00:00:00Z","device":{{"name":"TestConsole 1"}},"gatt":[{{"uuid":"fff0","characteristics":[{{"uuid":"fff1","properties":["notify"]}},{{"uuid":"fff2","properties":["write"]}}]}}]}}
{{"type":"packet","t":1000,"kind":"notify","chr":"fff1","data":"f0b2784d67"}}
{{"type":"packet","t":2000,"kind":"notify","chr":"fff1","data":"f0b2"}}
{{"type":"packet","t":2050,"kind":"notify","chr":"fff1","data":"784d67"}}
{{"type":"note","t":2500,"text":"console","values":{{"speed":{noted}}}}}
"#
        );
        check_lines(&reg, Some("test-console"), "test", &ofp_capture::read(text.as_bytes()).unwrap())
    };
    let r = capture(12);
    assert!(r.errors.is_empty(), "{:#?}", r.errors);
    assert_eq!(r.decoded, 2);
    assert!(!capture(20).errors.is_empty());
}
