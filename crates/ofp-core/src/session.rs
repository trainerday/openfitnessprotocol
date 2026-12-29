//! The session reader: what to say to a connected device, and when, from what it last said.
//!
//! Every frame that goes out is one of the table's, unchanged. This file knows the time, the device's bytes and
//! the table; the engine turns what it decides into messages. Nothing is written from here in answer to a
//! notification: the next `tick` does it, so a frame is always chosen from everything heard so far.

use crate::bundle::{Framing, RespondMoment, RespondOn, Session, Table, CONTROL_POINTS, MAX_FRAME_BYTES, MAX_STATES, MAX_TRIES, MAX_WAIT_MS, MAX_WRITE_FRAMES, MIN_POLL_MS};
use crate::engine::normalize_uuid;
use crate::expr::Expr;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

/// What the device said this long ago says nothing about now: a status this old is not acted on, and a write that
/// took this long was hung.
const TOO_OLD_MS: u64 = 2000;

/// A hello the host has not finished writing by now is lost, and with it the answer to what this device is.
const LOST_HELLO_MS: u64 = 10_000;

/// The rest of a frame comes within this time, or not at all.
const REST_MS: u64 = 1000;

/// The reply to a command has the command byte plus this.
const REPLY: u8 = 0x10;

/// What the device's bytes turned out to be.
pub(crate) enum Heard {
    /// It is the device the table is about.
    Identified,
    /// It answered, but as something else.
    OtherDevice,
    /// A whole good frame of an identified device.
    Frame(Vec<u8>),
}

/// What there is to do now.
pub(crate) enum Next<'a> {
    Nothing,
    Send(&'a [u8]),
    /// Every try to identify the device went unanswered.
    NoAnswer,
}

#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) enum Phase {
    /// The host was asked to subscribe.
    #[default]
    Offered,
    /// `tries` hellos are out; the last one may be answered until `until`.
    Identify { tries: u32, until: u64 },
    Live,
    /// A recording, or a link somebody else talks to: it is read and never written to.
    Replay,
    /// Not our device: nothing more is sent on this link.
    Over,
}

#[derive(Clone, Copy)]
struct Status {
    /// Which states are true: a bit for each, in the table's order.
    states: u32,
    at_ms: u64,
    /// Something was sent since, or a setup started that needs its own.
    used: bool,
}

impl Status {
    fn is_young(&self, now_ms: u64) -> bool {
        now_ms.saturating_sub(self.at_ms) < TOO_OLD_MS
    }
}

/// A setup that is under way.
struct Running {
    step: usize,
    stage: Stage,
    /// The state its steps need was not true: the rest of those steps are left out.
    blocked: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Stage {
    /// The step is next to go out.
    Next,
    /// The step is out; its reply may take until then.
    Reply(u64),
    /// Asked for a status before a step that needs one.
    Status(u64),
}

#[derive(Clone, Copy, Default)]
struct Rule {
    armed: bool,
    sent: u32,
    /// `every_ms` after the last one went out, also when it is armed again before that.
    due_ms: u64,
}

impl Rule {
    fn arm(&mut self) {
        self.armed = true;
        self.sent = 0;
    }
}

#[derive(Default)]
pub(crate) struct SessionRun {
    /// The table's index in the bundle, and the link's in the table.
    pub table: usize,
    pub link: usize,
    /// The device's own name.
    pub name: String,
    pub phase: Phase,
    /// The rider let go of it: nothing is sent until it is picked again.
    pub released: bool,
    /// The start of a frame that is not complete yet. Never longer than the longest frame.
    buffer: Vec<u8>,
    /// When the last piece of it came.
    buffer_ms: u64,
    /// When the last tick was.
    ticked_ms: Option<u64>,
    /// Since when the host is busy with a write.
    outstanding: Option<u64>,
    /// The last write was a step of the setup.
    step_out: bool,
    /// What went out in the last `MIN_POLL_MS`, and when.
    recent: Vec<(Vec<u8>, u64)>,
    /// The latest status, however old. `None`: there was none yet, or it was forgotten.
    status: Option<Status>,
    /// Polls sent since the last status.
    unanswered: u32,
    poll_due_ms: u64,
    /// A poll went out since the start, or since the status was forgotten: nothing else goes before it.
    polled: bool,
    /// The first setup has not started yet.
    first: bool,
    /// A setup has to be done.
    owed: bool,
    /// No setup starts before this.
    setup_due_ms: u64,
    /// The first `again_when` frame since the last setup started.
    again_since: Option<u64>,
    /// Setups started since the device last gave a status outside one, or since the first one that `failed`.
    setups: u32,
    /// A step could not be written, and no setup came to its end since.
    failed: bool,
    running: Option<Running>,
    rules: Vec<Rule>,
}

fn just_sent(recent: &[(Vec<u8>, u64)], frame: &[u8]) -> bool {
    recent.iter().any(|(sent, _)| sent == frame)
}

fn holds(e: &Expr, frame: &[u8]) -> bool {
    e.eval(frame).unwrap_or(0.0) != 0.0
}

impl Framing {
    /// Take the whole good frames off the front of `buffer`. What stays may still become one.
    fn split(&self, buffer: &mut Vec<u8>, frames: &mut Vec<Vec<u8>>) {
        loop {
            let start = buffer.iter().position(|b| *b == self.start).unwrap_or(buffer.len());
            buffer.drain(..start);
            let Some(command) = buffer.get(1) else { return };
            if let Some(&length) = self.lengths.get(command) {
                if buffer.len() < length {
                    return;
                }
                let sum = buffer[..length - 1].iter().fold(0u8, |a, b| a.wrapping_add(*b));
                if sum == buffer[length - 1] {
                    frames.push(buffer.drain(..length).collect());
                    continue;
                }
            }
            // not a frame, or one that was cut off: a good one may start inside it
            buffer.remove(0);
        }
    }
}

impl SessionRun {
    pub fn new(table: usize, link: usize, name: &str, spec: &Session) -> SessionRun {
        SessionRun { table, link, name: name.into(), first: true, owed: true, rules: vec![Rule::default(); spec.respond.len()], ..SessionRun::default() }
    }

    /// The host is connected and subscribed. When it was already, this is about something else.
    pub fn connected(&mut self) {
        if self.phase == Phase::Offered {
            self.phase = Phase::Identify { tries: 0, until: 0 };
        }
    }

    /// The host finished a write. A setup is no good without one of its steps; anything else that failed counts
    /// as sent: it gets no answer, and its wait runs out.
    pub fn written(&mut self, spec: &Session, ok: bool, now_ms: u64) {
        let Some(since) = self.outstanding.take() else { return };
        if !ok && self.step_out && self.running.is_some() {
            self.failed = true;
            self.setup_again(spec, now_ms + spec.setup.retry_ms);
        }
        // the device can only answer from now on
        let late = now_ms.saturating_sub(since);
        if let Phase::Identify { until, .. } = &mut self.phase {
            *until += late;
        }
        if let Some(Running { stage: Stage::Reply(until) | Stage::Status(until), .. }) = &mut self.running {
            *until += late;
        }
        if late >= TOO_OLD_MS {
            self.forget_status(spec, now_ms);
        }
    }

    /// What was known about the device may be long over: ask again, as on a new link.
    pub fn forget_status(&mut self, spec: &Session, now_ms: u64) {
        self.status = None;
        self.unanswered = 0;
        self.polled = false;
        if self.running.is_some() {
            self.setup_again(spec, now_ms);
        }
    }

    /// Bytes from the device, in whatever pieces they come.
    pub fn receive(&mut self, spec: &Session, data: &[u8], now_ms: u64) -> Vec<Heard> {
        let mut heard = Vec::new();
        if matches!(self.phase, Phase::Offered | Phase::Over) {
            return heard;
        }
        if now_ms.saturating_sub(self.buffer_ms) >= REST_MS {
            self.buffer.clear();
        }
        self.buffer_ms = now_ms;
        let mut frames = Vec::new();
        for b in data {
            // one at a time, so the buffer never holds more than one frame's worth
            self.buffer.push(*b);
            spec.framing.split(&mut self.buffer, &mut frames);
        }
        for frame in frames {
            match self.phase {
                Phase::Live => {
                    self.on_frame(spec, &frame, now_ms);
                    heard.push(Heard::Frame(frame));
                }
                Phase::Replay => heard.push(Heard::Frame(frame)),
                // what it says before it was asked is no answer
                Phase::Identify { tries, .. } if tries > 0 => {
                    if frame == spec.identify.expect {
                        self.phase = Phase::Live;
                        heard.push(Heard::Identified);
                    } else if frame.get(1) == spec.identify.expect.get(1) {
                        self.phase = Phase::Over;
                        heard.push(Heard::OtherDevice);
                    }
                }
                _ => {}
            }
        }
        heard
    }

    fn on_frame(&mut self, spec: &Session, frame: &[u8], now_ms: u64) {
        if holds(&spec.status.when, frame) {
            self.on_status(spec, frame, now_ms);
        }
        if let Some(run) = &mut self.running {
            let command = spec.setup.steps.get(run.step).and_then(|s| s.send.get(1));
            if matches!(run.stage, Stage::Reply(_)) && command.map(|c| c.wrapping_add(REPLY)) == frame.get(1).copied() {
                run.step += 1;
                run.stage = Stage::Next;
            }
        }
        for (rule, r) in spec.respond.iter().zip(&mut self.rules) {
            // before this rule's own first frame it is the late answer to an earlier one
            if r.armed && r.sent > 0 && holds(&rule.until, frame) {
                r.armed = false;
            }
        }
        if holds(&spec.setup.again_when, frame) {
            // from here on a setup needs its own fresh status, also when none was done yet
            self.first = false;
            self.failed = false;
            self.setups = 0;
            let after = spec.setup.again_after_ms;
            // a device that keeps saying it does not put its setup off for ever
            let latest = *self.again_since.get_or_insert(now_ms) + 3 * after;
            self.setup_again(spec, latest.min(now_ms + after));
        }
    }

    /// The setup that is under way, if any, ends here; all of it has to be done, not before `due_ms`.
    fn setup_again(&mut self, spec: &Session, due_ms: u64) {
        self.running = None;
        self.owed = true;
        self.setup_due_ms = self.setup_due_ms.max(due_ms);
        if self.setup_state(spec) != Some(true) {
            self.arm_setup_rules(spec);
        }
    }

    fn on_status(&mut self, spec: &Session, frame: &[u8], now_ms: u64) {
        let states = spec.states.values().enumerate().fold(0, |bits, (i, e)| bits | (u32::from(holds(e, frame)) << i));
        let before = self.status.filter(|s| s.is_young(now_ms)).map(|s| s.states);
        self.status = Some(Status { states, at_ms: now_ms, used: false });
        self.unanswered = 0;
        if !self.failed && self.running.is_none() {
            self.setups = 0;
        }
        if self.first {
            // the first setup waited for this
            self.setup_due_ms = now_ms;
            if self.setup_state(spec) == Some(false) {
                self.first = false;
                self.arm_setup_rules(spec);
            }
        }
        if let Some(run) = &mut self.running {
            if matches!(run.stage, Stage::Status(_)) {
                run.stage = Stage::Next;
            }
        }
        for (rule, r) in spec.respond.iter().zip(&mut self.rules) {
            if let RespondOn::Change { from, to } = &rule.on {
                match before {
                    // what happened in between is not known, nor whether an earlier change still counts
                    None => r.armed = false,
                    Some(before) if is_true(spec, before, from) && !is_true(spec, before, to) && is_true(spec, states, to) => r.arm(),
                    Some(_) => {}
                }
            }
            if rule.only_while.as_ref().is_some_and(|s| !is_true(spec, states, s)) {
                r.armed = false;
            }
        }
    }

    /// Whether the latest status, however old, had this state. `None`: not known. Without a state there is nothing
    /// against it.
    fn last_known(&self, spec: &Session, state: Option<&str>) -> Option<bool> {
        let Some(state) = state else { return Some(true) };
        self.status.map(|s| is_true(spec, s.states, state))
    }

    /// The state a setup needs. Known not to be true, none starts; unknown, one may: its steps ask for themselves.
    fn setup_state(&self, spec: &Session) -> Option<bool> {
        // the steps that have a state all name the same one
        self.last_known(spec, spec.setup.steps.iter().find_map(|s| s.only_while.as_deref()))
    }

    /// The latest status may be acted on: it is young, and nothing went out since. Whatever goes by a state needs this.
    fn is_sure(&self, now_ms: u64) -> bool {
        self.status.is_some_and(|s| !s.used && s.is_young(now_ms))
    }

    /// The rules that follow a setup. One that is still at it goes on as it was.
    fn arm_setup_rules(&mut self, spec: &Session) {
        for (rule, r) in spec.respond.iter().zip(&mut self.rules) {
            if rule.on == RespondOn::Moment(RespondMoment::Setup) && !r.armed {
                r.arm();
            }
        }
    }

    /// The one frame to write now, if any. Nothing while the host is still busy with the last one.
    pub fn next<'a>(&mut self, spec: &'a Session, now_ms: u64) -> Next<'a> {
        let slept = self.ticked_ms.replace(now_ms).is_some_and(|t| now_ms.saturating_sub(t) >= TOO_OLD_MS);
        if slept && self.phase == Phase::Live {
            // the host stood still (a phone puts apps to sleep) and the device did not
            self.forget_status(spec, now_ms);
        }
        if let Some(since) = self.outstanding {
            if matches!(self.phase, Phase::Identify { .. }) && now_ms.saturating_sub(since) >= LOST_HELLO_MS {
                self.phase = Phase::Over;
                return Next::NoAnswer;
            }
            return Next::Nothing;
        }
        self.step_out = false;
        self.recent.retain(|(_, at)| now_ms.saturating_sub(*at) < MIN_POLL_MS);
        let next = match self.phase {
            Phase::Offered | Phase::Replay | Phase::Over => None,
            Phase::Identify { until, .. } if now_ms < until => None,
            Phase::Identify { tries, .. } if tries >= spec.identify.tries => {
                self.phase = Phase::Over;
                return Next::NoAnswer;
            }
            Phase::Identify { tries, .. } => {
                // the end of a frame that began before it would hide the answer
                self.buffer.clear();
                self.phase = Phase::Identify { tries: tries + 1, until: now_ms + spec.identify.wait_ms };
                Some(spec.identify.send.as_slice())
            }
            Phase::Live => self.next_live(spec, now_ms),
        };
        let Some(frame) = next else { return Next::Nothing };
        self.outstanding = Some(now_ms);
        self.recent.push((frame.to_vec(), now_ms));
        if let Some(s) = &mut self.status {
            s.used = true;
        }
        Next::Send(frame)
    }

    /// The poll, unless one has only just gone out.
    fn poll<'a>(&mut self, spec: &'a Session, now_ms: u64) -> Option<&'a [u8]> {
        if just_sent(&self.recent, &spec.status.poll) {
            return None;
        }
        self.unanswered = self.unanswered.saturating_add(1);
        self.poll_due_ms = now_ms + spec.status.every_ms;
        Some(&spec.status.poll)
    }

    fn next_live<'a>(&mut self, spec: &'a Session, now_ms: u64) -> Option<&'a [u8]> {
        if !self.polled {
            let poll = self.poll(spec, now_ms)?;
            self.polled = true;
            // a setup waits for the answer, but not for ever
            self.setup_due_ms = self.setup_due_ms.max(self.poll_due_ms);
            return Some(poll);
        }
        if self.running.is_none() {
            self.start_setup(spec, now_ms);
        }
        if let Some(frame) = self.next_step(spec, now_ms) {
            return Some(frame);
        }
        for (i, rule) in spec.respond.iter().enumerate() {
            let r = self.rules[i];
            let by_state = rule.only_while.is_some() || matches!(rule.on, RespondOn::Change { .. });
            let allowed = !by_state || (self.is_sure(now_ms) && self.last_known(spec, rule.only_while.as_deref()) == Some(true));
            if r.armed && now_ms >= r.due_ms && allowed && !just_sent(&self.recent, &rule.send) {
                let sent = r.sent + 1;
                self.rules[i] = Rule { armed: sent < rule.max, sent, due_ms: now_ms + rule.every_ms };
                return Some(&rule.send);
            }
        }
        // a setup asks for a status itself, when it needs one
        if now_ms >= self.poll_due_ms && self.running.is_none() {
            return self.poll(spec, now_ms);
        }
        None
    }

    fn start_setup(&mut self, spec: &Session, now_ms: u64) {
        // the last poll had its time to be answered as well
        let silent = self.unanswered >= spec.setup.silent_polls && now_ms >= self.poll_due_ms;
        if silent && self.again_since.is_some() {
            // it asked for a setup and then went silent: its last status is from before that
            self.status = None;
        }
        if (self.owed || silent) && now_ms >= self.setup_due_ms && self.setups < spec.setup.tries && self.setup_state(spec) != Some(false) {
            self.running = Some(Running { step: 0, stage: Stage::Next, blocked: false });
            // the first setup may start from the status asked for just before it; a later one needs its own
            if let Some(s) = &mut self.status {
                s.used |= !self.first;
            }
            self.first = false;
            self.owed = false;
            self.setup_due_ms = now_ms + spec.setup.retry_ms;
            self.again_since = None;
            self.setups += 1;
            // a setup is not talked through: its own rules start again when it is done
            for (rule, r) in spec.respond.iter().zip(&mut self.rules) {
                r.armed &= rule.on != RespondOn::Moment(RespondMoment::Setup);
            }
        }
    }

    /// Go on with the setup that is under way: its next frame, when there is one to send now.
    fn next_step<'a>(&mut self, spec: &'a Session, now_ms: u64) -> Option<&'a [u8]> {
        let sure = self.is_sure(now_ms);
        let allowed = self.setup_state(spec) == Some(true);
        let run = self.running.as_mut()?;
        match run.stage {
            Stage::Reply(until) | Stage::Status(until) if now_ms < until => return None,
            Stage::Reply(_) => {
                run.step += 1;
                run.stage = Stage::Next;
            }
            Stage::Status(_) => {
                // nobody there: all of it again later
                self.setup_again(spec, now_ms + spec.setup.retry_ms);
                return None;
            }
            Stage::Next => {}
        }
        while let Some(step) = spec.setup.steps.get(run.step) {
            if step.only_while.is_some() {
                // the device may have been started since the last step
                if !run.blocked && !sure {
                    let poll = self.poll(spec, now_ms)?;
                    if let Some(run) = &mut self.running {
                        run.stage = Stage::Status(now_ms + step.wait_ms.max(spec.status.every_ms));
                    }
                    return Some(poll);
                }
                run.blocked |= !allowed;
                if run.blocked {
                    run.step += 1;
                    continue;
                }
            }
            if just_sent(&self.recent, &step.send) {
                return None;
            }
            run.stage = Stage::Reply(now_ms + step.wait_ms);
            self.step_out = true;
            return Some(&step.send);
        }
        // the end; what was left out is still to be done
        self.owed = run.blocked;
        self.running = None;
        self.failed = false;
        self.arm_setup_rules(spec);
        None
    }
}

fn is_true(spec: &Session, states: u32, name: &str) -> bool {
    spec.states.keys().position(|k| k == name).is_some_and(|i| states & (1 << i) != 0)
}

/// A session table is refused when it could write where, what or as often as OFP does not.
pub(crate) fn check(t: &Table) -> Result<(), String> {
    let fail = |why: String| Err(format!("table {}: session: {why}", t.id));
    if (t.reader == "session") != t.session.is_some() {
        return fail("reader: session needs `session`, and only it has one".into());
    }
    let Some(s) = &t.session else { return Ok(()) };
    if t.notify.is_some() || t.start.is_some() || t.poll.is_some() {
        return fail("notify, start and poll are for reader: notify".into());
    }
    // the device's name is all there is to go by when the app offers it
    if t.matches.iter().any(|m| m.name_prefix.as_deref().is_none_or(|n| n.trim().is_empty()) || m.manufacturer_id.is_some() || m.service.is_some() || m.when.is_some() || m.min_length > 0) {
        return fail("a match rule names the device (name_prefix), and nothing else".into());
    }
    for l in &s.links {
        let chr = normalize_uuid(&l.write);
        if CONTROL_POINTS.iter().any(|c| normalize_uuid(c) == chr) {
            return fail(format!("writes to a control point ({chr}): that is control, which OFP does not do"));
        }
    }
    let mut frames = vec![&s.identify.send, &s.status.poll];
    frames.extend(s.setup.steps.iter().map(|x| &x.send));
    frames.extend(s.respond.iter().map(|x| &x.send));
    if frames.len() > MAX_WRITE_FRAMES || frames.iter().any(|f| f.is_empty() || f.len() > MAX_FRAME_BYTES) {
        return fail(format!("at most {MAX_WRITE_FRAMES} frames in all, of 1 to {MAX_FRAME_BYTES} bytes"));
    }
    if s.framing.lengths.values().any(|l| !(2..=MAX_FRAME_BYTES).contains(l)) {
        return fail(format!("framing: lengths are 2 to {MAX_FRAME_BYTES}"));
    }
    let mut whole = Vec::new();
    s.framing.split(&mut s.identify.expect.clone(), &mut whole);
    if whole.len() != 1 || whole[0] != s.identify.expect {
        return fail("identify: expect is not one whole frame with a right checksum".into());
    }
    // a status counts for TOO_OLD_MS: polled any slower, no change from one state to another would ever be seen
    if s.status.every_ms > TOO_OLD_MS / 2 {
        return fail(format!("status: every_ms is at most {}", TOO_OLD_MS / 2));
    }
    let mut waits = vec![s.identify.wait_ms, s.status.every_ms, s.setup.again_after_ms, s.setup.retry_ms];
    waits.extend(s.respond.iter().map(|x| x.every_ms));
    if waits.iter().any(|ms| *ms < MIN_POLL_MS) {
        return fail(format!("every_ms, retry_ms, again_after_ms and the wait_ms of identify must be at least {MIN_POLL_MS}"));
    }
    waits.extend(s.setup.steps.iter().map(|x| x.wait_ms));
    if waits.iter().any(|ms| *ms > MAX_WAIT_MS) {
        return fail(format!("no wait is longer than {MAX_WAIT_MS} ms"));
    }
    if [s.identify.tries, s.setup.tries].iter().chain(s.respond.iter().map(|r| &r.max)).any(|n| !(1..=MAX_TRIES).contains(n)) {
        return fail(format!("tries and max are 1 to {MAX_TRIES}"));
    }
    if s.setup.silent_polls == 0 {
        return fail("setup: silent_polls is at least 1".into());
    }
    if s.states.len() > MAX_STATES {
        return fail(format!("at most {MAX_STATES} states"));
    }
    let mut named: Vec<&String> = s.setup.steps.iter().filter_map(|x| x.only_while.as_ref()).collect();
    if named.windows(2).any(|w| w[0] != w[1]) {
        return fail("setup: all steps with `while` name the same state".into());
    }
    for r in &s.respond {
        named.extend(&r.only_while);
        if let RespondOn::Change { from, to } = &r.on {
            if from == to {
                return fail(format!("respond: from and to are both '{to}': that is no change"));
            }
            named.extend([from, to]);
        }
    }
    if let Some(n) = named.iter().find(|n| !s.states.contains_key(**n)) {
        return fail(format!("there is no state '{n}'"));
    }
    let exprs = [&s.status.when, &s.setup.again_when].into_iter().chain(s.states.values()).chain(s.respond.iter().map(|r| &r.until));
    for e in exprs {
        if !e.within_limits() || e.uses() != (None, false) {
            return fail("an expression is too large, or does not read fixed positions only".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::{Core, DiscoveredCharacteristic, Message};
    use alloc::string::ToString;
    use alloc::vec::Vec;
    use serde_json::{json, Value};

    const HELLO: &str = "f0a0";
    const WAKE: &str = "f0a1";
    const POLL: &str = "f0a2";
    const RESET: &str = "f0a5";
    const CONFIRM: &str = "f0a7";
    const UNLOCK: &str = "f0af";

    /// Its frames are start, command, one value and checksum. Status (b2): 1 = stopped, 2 = starting.
    fn frame(command: u8, value: u8) -> [u8; 4] {
        [0xf0, command, value, 0xf0u8.wrapping_add(command).wrapping_add(value)]
    }

    fn bundle() -> Value {
        let is = |at: usize, v: u8| json!({ "bin": ["eq", { "u8": at }, { "num": v }] });
        json!({ "version": 1, "fields": [], "tables": [{
            "id": "t", "name": "T", "reader": "session", "version": 1, "match": [{ "name_prefix": "T" }], "stale_after_ms": 5000, "fields": [],
            "session": {
                "links": [{ "service": "fff0", "notify": "fff1", "write": "fff2" }],
                "framing": { "start": 0xf0, "lengths": { "176": 4, "177": 4, "178": 4, "181": 4, "191": 4, "192": 4 }, "checksum": "sum8" },
                "identify": { "send": [0xf0, 0xa0], "expect": frame(0xb0, 1), "tries": 3, "wait_ms": 1000 },
                "status": { "when": is(1, 0xb2), "poll": [0xf0, 0xa2], "every_ms": 500 },
                "states": { "stopped": is(2, 1), "starting": is(2, 2) },
                "setup": { "steps": [{ "send": [0xf0, 0xa1], "wait_ms": 500 }, { "send": [0xf0, 0xa5], "while": "stopped", "wait_ms": 500 }],
                    "again_when": is(1, 0xc0), "again_after_ms": 1000, "silent_polls": 6, "retry_ms": 2000, "tries": 3 },
                "respond": [
                    { "send": [0xf0, 0xaf], "on": "setup", "until": is(1, 0xbf), "every_ms": 1000, "max": 3 },
                    { "send": [0xf0, 0xa7], "on": { "from": "stopped", "to": "starting" }, "while": "starting", "until": is(1, 0xb7), "every_ms": 1000, "max": 3 }]
            } }] })
    }

    /// At each time: what the device says (command 0: nothing), then what a tick writes ("": nothing).
    fn play(core: &mut Core, rows: &[(u64, (u8, u8), &str)]) {
        for (now, (command, value), expected) in rows {
            if *command != 0 {
                core.on_notification("d", "fff1", &frame(*command, *value), *now);
            }
            let sent: Vec<_> = core.tick(*now).into_iter().filter_map(|m| if let Message::Write { write, .. } = m { Some(write.data) } else { None }).collect();
            assert_eq!(sent.concat(), *expected, "at {now}");
            core.on_written("d", "fff2", true, *now);
        }
    }

    fn offer(core: &mut Core, now: u64) {
        let found = ["fff1", "fff2"].map(|c| DiscoveredCharacteristic { service: "fff0".into(), characteristic: c.into() });
        assert_eq!(core.on_discovered("d", "T1", &found, now).len(), 1);
        core.on_connected("d", now);
    }

    fn offered(bundle: &Value) -> Core {
        let mut core = Core::new(&bundle.to_string()).unwrap();
        offer(&mut core, 0);
        core
    }

    /// Identified, set up, and the unlock answered.
    fn ready() -> Core {
        let mut core = offered(&bundle());
        play(&mut core, &[(100, (0, 0), HELLO), (200, (0xb0, 1), POLL), (300, (0xb2, 1), WAKE), (400, (0xb1, 0), POLL), (500, (0xb2, 1), RESET), (600, (0xb5, 0), UNLOCK), (700, (0xbf, 0), "")]);
        core
    }

    #[test]
    fn a_state_from_before_a_hung_write_is_not_acted_on() {
        let mut core = ready();
        assert_eq!(core.tick(900).len(), 1, "a poll, and the host does not finish it");
        core.on_notification("d", "fff1", &frame(0xb2, 2), 1000);
        assert!(!core.tick(5800).iter().any(|m| matches!(m, Message::Write { .. })));
        core.on_written("d", "fff2", true, 5800);
        play(&mut core, &[(5900, (0, 0), POLL), (6000, (0xb2, 2), ""), (6400, (0, 0), POLL), (6500, (0xb2, 1), ""), (6900, (0, 0), POLL), (7000, (0xb2, 2), CONFIRM)]);
    }

    #[test]
    fn a_late_answer_to_an_earlier_unlock_does_not_end_the_one_of_this_setup() {
        let mut core = ready();
        // a second setup starts retry_ms after the first one at the earliest
        play(&mut core, &[(900, (0, 0), POLL), (1000, (0xb2, 1), ""), (1300, (0xc0, 0), ""), (1400, (0, 0), POLL), (1500, (0xb2, 1), ""), (1900, (0, 0), POLL), (2000, (0xb2, 1), ""), (2300, (0, 0), WAKE)]);
        // a later setup asks for a status of its own
        play(&mut core, &[(2400, (0xb1, 0), POLL), (2500, (0xb2, 1), RESET), (2600, (0xbf, 0), ""), (2700, (0xb5, 0), UNLOCK), (3700, (0, 0), UNLOCK)]);
        // moving: asked for again while the unlock is still at it, which changes nothing: this is its answer
        play(&mut core, &[(3800, (0xb2, 9), POLL), (3900, (0xc0, 0), ""), (4000, (0xbf, 0), "")]);
        // and once more: the answer to the last one comes in before the new one is out, which waits its time
        play(&mut core, &[(4100, (0xc0, 0), ""), (4200, (0xbf, 0), ""), (4300, (0, 0), POLL), (4600, (0, 0), ""), (4700, (0, 0), UNLOCK), (5700, (0, 0), UNLOCK)]);
    }

    #[test]
    fn only_the_first_step_of_the_first_setup_goes_by_the_first_status() {
        let mut b = bundle();
        b["tables"][0]["session"]["setup"]["steps"][0]["while"] = json!("stopped");
        let mut core = offered(&b);
        play(&mut core, &[(100, (0, 0), HELLO), (200, (0xb0, 1), POLL), (300, (0xb2, 1), WAKE), (400, (0xb1, 0), POLL), (500, (0xb2, 1), RESET), (600, (0xb5, 0), UNLOCK)]);
        play(&mut core, &[(700, (0xbf, 0), ""), (900, (0, 0), POLL), (1000, (0xb2, 1), ""), (1300, (0xc0, 0), ""), (1400, (0, 0), POLL), (1500, (0xb2, 1), ""), (1900, (0, 0), POLL), (2000, (0xb2, 1), "")]);
        // retry_ms after the first one started
        play(&mut core, &[(2300, (0, 0), POLL), (2400, (0xb2, 1), WAKE)]);
    }

    #[test]
    fn a_step_that_can_never_be_written_is_tried_so_often_and_no_more() {
        let mut core = offered(&bundle());
        let mut resets = Vec::new();
        for now in (100..60_000).step_by(100) {
            if now == 30_000 {
                assert_eq!(resets.len(), 3);
                core.on_notification("d", "fff1", &frame(0xc0, 0), now);
            }
            for m in core.tick(now) {
                let Message::Write { write, .. } = m else { continue };
                core.on_written("d", "fff2", write.data != RESET, now);
                match write.data.as_str() {
                    HELLO => drop(core.on_notification("d", "fff1", &frame(0xb0, 1), now + 20)),
                    POLL => drop(core.on_notification("d", "fff1", &frame(0xb2, 1), now + 20)),
                    RESET => resets.push(now),
                    _ => {}
                }
            }
        }
        assert_eq!(resets.len(), 6, "the device asked for it once more: {resets:?}");
        assert!(resets.windows(2).all(|w| w[1] - w[0] >= 2000));
    }

    #[test]
    fn released_it_is_left_alone_and_picked_again_it_starts_from_a_new_status() {
        let mut core = ready();
        assert_eq!(core.release_source("t:d").len(), 1);
        play(&mut core, &[(9000, (0, 0), "")]);
        // the link never dropped: go on
        assert!(!core.use_source("t:d", 9000).unwrap().iter().any(|m| matches!(m, Message::Connect { .. })));
        play(&mut core, &[(9100, (0, 0), POLL)]);
        // it did drop: that link is the app's to open
        core.on_disconnected("d", 9200);
        core.release_source("t:d");
        assert!(core.use_source("t:d", 9200).is_err());
        // released with the hello under way: the host is told to let the link go, so it cannot be picked on it
        offer(&mut core, 9300);
        play(&mut core, &[(9400, (0, 0), HELLO)]);
        assert!(matches!(core.release_source("t:d")[..], [Message::Disconnect { .. }]));
        play(&mut core, &[(9500, (0xb0, 1), ""), (9900, (0, 0), "")]);
        assert!(core.use_source("t:d", 9900).is_err());
    }

    #[test]
    fn a_change_with_a_gap_in_it_is_no_change_and_one_from_before_a_gap_is_over() {
        // stopped, a sleep, starting: when that happened is not known
        let mut core = ready();
        play(&mut core, &[(900, (0, 0), POLL), (1000, (0xb2, 1), ""), (61_000, (0, 0), POLL), (61_100, (0xb2, 2), ""), (61_500, (0, 0), POLL), (61_600, (0xb2, 2), "")]);
        // seen to start, and then a sleep before the confirmation
        let mut core = ready();
        play(&mut core, &[(900, (0, 0), POLL)]);
        core.on_notification("d", "fff1", &frame(0xb2, 2), 1000);
        play(&mut core, &[(61_000, (0, 0), POLL), (61_100, (0xb2, 2), ""), (61_500, (0, 0), POLL), (61_600, (0xb2, 2), "")]);
    }

    #[test]
    fn moving_when_we_connect_it_gets_the_unlock_and_its_setup_once_it_stopped() {
        let mut core = offered(&bundle());
        play(&mut core, &[(100, (0, 0), HELLO), (200, (0xb0, 1), POLL), (300, (0xb2, 9), UNLOCK), (400, (0xbf, 0), ""), (700, (0, 0), POLL), (800, (0xb2, 9), "")]);
        play(&mut core, &[(1200, (0, 0), POLL), (1300, (0xb2, 1), WAKE), (1400, (0xb1, 0), POLL), (1500, (0xb2, 1), RESET)]);
    }

    #[test]
    fn no_frame_goes_out_twice_within_the_shortest_interval() {
        // the same bytes for two purposes, and steps that wait for nothing
        let mut b = bundle();
        let s = &mut b["tables"][0]["session"];
        s["respond"][0]["send"] = json!([0xf0, 0xa1]);
        s["status"]["every_ms"] = json!(200);
        for i in 0..2 {
            s["setup"]["steps"][i]["wait_ms"] = json!(0);
        }
        s["setup"]["steps"].as_array_mut().unwrap().push(json!({ "send": [0xf0, 0xa1], "wait_ms": 0 }));
        let mut core = offered(&b);
        let mut sent: Vec<(u64, alloc::string::String)> = Vec::new();
        for now in (10..20_000).step_by(10) {
            for m in core.tick(now) {
                let Message::Write { write, .. } = m else { continue };
                assert!(!sent.iter().any(|(at, data)| *data == write.data && now - at < 200), "{} at {now}: {sent:?}", write.data);
                core.on_written("d", "fff2", true, now);
                match write.data.as_str() {
                    HELLO => drop(core.on_notification("d", "fff1", &frame(0xb0, 1), now)),
                    POLL => drop(core.on_notification("d", "fff1", &frame(0xb2, 1), now)),
                    _ => {}
                }
                sent.push((now, write.data));
            }
        }
        assert!(sent.iter().filter(|(_, data)| data == WAKE).count() >= 3, "{sent:?}");
    }

    #[test]
    fn a_replayed_link_is_read_and_never_written_to() {
        let mut core = Core::new(&bundle().to_string()).unwrap();
        let found = ["fff1", "fff2"].map(|c| DiscoveredCharacteristic { service: "fff0".into(), characteristic: c.into() });
        assert!(core.replay_link("d", "Other", &found, 0).is_empty());
        let m = core.replay_link("d", "T1", &found, 0);
        assert!(matches!(m[..], [Message::SourceAppeared { .. }, Message::SourceInUse { .. }]), "{m:?}");
        core.on_connected("d", 0);
        for now in (100..60_000).step_by(100) {
            core.on_notification("d", "fff1", &frame(if now % 1000 == 0 { 0xc0 } else { 0xb2 }, 1), now);
            assert!(core.tick(now).is_empty());
        }
        core.release_source("t:d");
        core.use_source("t:d", 60_000).unwrap();
        assert!(core.tick(60_100).is_empty());
    }

    #[test]
    fn refuses_what_a_session_may_not_do() {
        let refused = |at: &str, v: Value| {
            let mut b = bundle();
            *b["tables"][0].pointer_mut(at).unwrap() = v;
            Core::new(&b.to_string()).err().unwrap_or_default()
        };
        assert!(refused("/session", Value::Null).contains("needs `session`"));
        assert!(refused("/reader", json!("broadcast")).contains("reader: session"));
        assert!(refused("/session/identify/expect/3", json!(2)).contains("checksum"));
        assert!(refused("/session/framing/lengths/176", json!(1)).contains("lengths"));
        assert!(refused("/session/respond/0/max", json!(11)).contains("1 to 10"));
        assert!(refused("/session/setup/retry_ms", json!(u64::MAX)).contains("no wait"));
        assert!(refused("/session/states/stopped", json!({ "part": 0 })).contains("fixed positions"));
    }
}
