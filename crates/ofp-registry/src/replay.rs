//! Runs a capture through the core: the same path a live device takes.

use ofp_capture::{unhex, GattService, Line, PacketKind};
use ofp_core::{Advertisement, Core, DiscoveredCharacteristic, Message};
use std::collections::BTreeMap;

/// The device id a capture is replayed under.
const CAPTURE_DEVICE: &str = "capture";

#[derive(Clone, Debug)]
pub struct Decoded {
    pub t: u64,
    pub source_id: String,
    pub fields: BTreeMap<String, f64>,
    pub stale: bool,
}

#[derive(Default, Debug)]
pub struct Stats {
    pub adverts: usize,
    /// Notifications from a connected device.
    pub notifications: usize,
    pub other_packets: usize,
    /// Advertisements that produced values.
    pub decoded: usize,
    pub out_of_range: BTreeMap<String, usize>,
    /// source id → display name
    pub sources: BTreeMap<String, String>,
    pub stale_events: usize,
    pub duration_ms: u64,
    pub longest_gap_ms: u64,
}

pub fn values_of(fields: &BTreeMap<String, serde_json::Value>) -> BTreeMap<String, f64> {
    fields.iter().filter_map(|(k, v)| v.as_f64().map(|v| (k.clone(), v))).collect()
}

/// Collects what the core says into a timeline and statistics.
#[derive(Default)]
pub struct Collector {
    pub timeline: Vec<Decoded>,
    pub stats: Stats,
}

impl Collector {
    pub fn take(&mut self, messages: Vec<Message>) {
        for m in messages {
            match m {
                Message::SourceAppeared { source_id, name, .. } => {
                    self.stats.sources.insert(source_id, name);
                }
                Message::Values { source_id, t, fields, out_of_range, stale, .. } => {
                    if !stale {
                        self.stats.decoded += 1;
                    }
                    for k in out_of_range {
                        *self.stats.out_of_range.entry(k).or_default() += 1;
                    }
                    self.timeline.push(Decoded { t, source_id, fields: values_of(&fields), stale });
                }
                Message::SourceStale { .. } => self.stats.stale_events += 1,
                Message::SourceInUse { .. } | Message::SourceLost { .. } | Message::Connect { .. } | Message::Disconnect { .. } | Message::Write { .. } | Message::NotThisDevice { .. } => {}
            }
        }
    }
}

/// What a recording's header says was found on the device, as the core takes it.
pub fn characteristics_of(gatt: &[GattService]) -> Vec<DiscoveredCharacteristic> {
    gatt.iter().flat_map(|g| g.characteristics.iter().map(|c| DiscoveredCharacteristic { service: g.uuid.clone(), characteristic: c.uuid.clone() })).collect()
}

pub fn replay(core: &mut Core, lines: &[Line]) -> Result<Collector, String> {
    let mut c = Collector::default();
    let mut next_tick = 1000u64;
    let mut last_adv: Option<u64> = None;
    // A recording of a connected device holds its notifications, not the advert that led to the
    // connection. Play that part: the device is heard (name and services from the header), every
    // table that knows it is used, and the connection is made. What a session asked is not in it either: its link
    // is taken as identified.
    let (name, services, found) = match lines.first() {
        Some(Line::Header { device, gatt, .. }) => {
            let mut services = device.services.clone();
            services.extend(gatt.iter().map(|g| g.uuid.clone()));
            (device.name.clone(), services, characteristics_of(gatt))
        }
        _ => (None, Vec::new(), Vec::new()),
    };
    if lines.iter().any(|l| matches!(l, Line::Packet { kind: PacketKind::Notify, .. })) {
        let appeared = core.on_advertisement(&Advertisement { device_id: CAPTURE_DEVICE, name: name.as_deref(), rssi: None, manufacturer_data: &[], services: &services, now_ms: 0 });
        for m in &appeared {
            if let Message::SourceAppeared { source_id, connectable: true, .. } = m {
                let _ = core.use_source(source_id, 0);
            }
        }
        c.take(appeared);
        c.take(core.replay_link(CAPTURE_DEVICE, name.as_deref().unwrap_or_default(), &found, 0));
        core.on_connected(CAPTURE_DEVICE, 0);
    }
    for line in lines {
        let t = line.t();
        // (lines built in memory are not limited like a file read: no overflow at the largest times)
        if t > next_tick.saturating_add(60_000) {
            c.take(core.tick(next_tick.saturating_add(30_000)));
            next_tick = t - t % 1000;
        }
        while next_tick <= t {
            c.take(core.tick(next_tick));
            match next_tick.checked_add(1000) {
                Some(n) => next_tick = n,
                None => break,
            }
        }
        c.stats.duration_ms = c.stats.duration_ms.max(t);
        if let Line::Packet { kind, name, rssi, mfr, chr, data, .. } = line {
            if *kind == PacketKind::Notify {
                c.stats.notifications += 1;
                if let Some(prev) = last_adv {
                    c.stats.longest_gap_ms = c.stats.longest_gap_ms.max(t.saturating_sub(prev));
                }
                last_adv = Some(t);
                let bytes = unhex(data.as_deref().unwrap_or(""))?;
                c.take(core.on_notification(CAPTURE_DEVICE, chr.as_deref().unwrap_or(""), &bytes, t));
                continue;
            }
            if *kind != PacketKind::Adv {
                c.stats.other_packets += 1;
                continue;
            }
            c.stats.adverts += 1;
            if let Some(prev) = last_adv {
                c.stats.longest_gap_ms = c.stats.longest_gap_ms.max(t.saturating_sub(prev));
            }
            last_adv = Some(t);
            let data = unhex(mfr.as_deref().unwrap_or(""))?;
            c.take(core.on_advertisement(&Advertisement { device_id: CAPTURE_DEVICE, name: name.as_deref(), rssi: *rssi, manufacturer_data: &data, services: &services, now_ms: t }));
        }
    }
    Ok(c)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ofp_capture::{header, DeviceInfo};
    use std::collections::BTreeMap;

    #[test]
    fn the_largest_times_end_the_replay_instead_of_hanging_it() {
        let reg = crate::registry::load(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../registry")).unwrap();
        let lines = vec![
            header("test", DeviceInfo::default(), vec![]),
            Line::adv(1000, None, None, &[2, 1], BTreeMap::new()),
            Line::adv(u64::MAX - 1, None, None, &[2, 1], BTreeMap::new()),
            Line::adv(u64::MAX, None, None, &[2, 1], BTreeMap::new()),
            Line::adv(5, None, None, &[2, 1], BTreeMap::new()),
        ];
        let c = replay(&mut reg.core(), &lines).unwrap();
        assert_eq!(c.stats.adverts, 4);
    }
}
