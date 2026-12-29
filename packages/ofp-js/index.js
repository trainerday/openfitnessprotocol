// Open Fitness Protocol for JavaScript apps.
//
// OFP has no Bluetooth of its own. An app wires up four things:
//   1. new Ofp({ engine, bundle, iRead: [...services the app reads itself] })
//   2. ofp.advertisement(...)      for every advertisement its scanner hears, unfiltered
//   3. on.device / on.values       devices OFP recognises, and their readings
//   4. ofp.use(id) / ofp.release(id) when the rider picks one or lets it go
//
// The engine is the OFP core: WebAssembly where the runtime has it (`wasmEngine`), or the same core
// translated to plain JavaScript where it does not, such as React Native's Hermes (`moduleEngine`).
// No dependencies, no Node or browser globals beyond typed arrays.

function utf8Encode(text) {
  const out = [];
  for (let i = 0; i < text.length; i++) {
    let c = text.charCodeAt(i);
    if (c >= 0xd800 && c <= 0xdbff && i + 1 < text.length) {
      const d = text.charCodeAt(i + 1);
      if (d >= 0xdc00 && d <= 0xdfff) { c = 0x10000 + ((c - 0xd800) << 10) + (d - 0xdc00); i++; }
    }
    if (c < 0x80) out.push(c);
    else if (c < 0x800) out.push(0xc0 | (c >> 6), 0x80 | (c & 63));
    else if (c < 0x10000) out.push(0xe0 | (c >> 12), 0x80 | ((c >> 6) & 63), 0x80 | (c & 63));
    else out.push(0xf0 | (c >> 18), 0x80 | ((c >> 12) & 63), 0x80 | ((c >> 6) & 63), 0x80 | (c & 63));
  }
  return out;
}

function utf8Decode(bytes) {
  let s = '';
  for (let i = 0; i < bytes.length; ) {
    const b = bytes[i++];
    let c;
    if (b < 0x80) c = b;
    else if (b < 0xe0) c = ((b & 31) << 6) | (bytes[i++] & 63);
    else if (b < 0xf0) { c = ((b & 15) << 12) | ((bytes[i] & 63) << 6) | (bytes[i + 1] & 63); i += 2; }
    else { c = ((b & 7) << 18) | ((bytes[i] & 63) << 12) | ((bytes[i + 1] & 63) << 6) | (bytes[i + 2] & 63); i += 3; }
    if (c >= 0x10000) { c -= 0x10000; s += String.fromCharCode(0xd800 + (c >> 10), 0xdc00 + (c & 1023)); } else s += String.fromCharCode(c);
  }
  return s;
}

const HEX = [];
for (let i = 0; i < 256; i++) HEX.push((i < 16 ? '0' : '') + i.toString(16));

/** Bytes (Uint8Array, Node Buffer, or number[]) as lower-case hex. */
export function toHex(bytes) {
  let s = '';
  for (let i = 0; i < bytes.length; i++) s += HEX[bytes[i] & 0xff];
  return s;
}

/** Base64 (what React Native BLE libraries hand over) as hex. */
export function base64ToHex(b64) {
  const A = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
  let s = '', buf = 0, bits = 0;
  for (let i = 0; i < b64.length; i++) {
    const v = A.indexOf(b64[i]);
    if (v < 0) continue;
    buf = (buf << 6) | v;
    bits += 6;
    if (bits >= 8) { bits -= 8; s += HEX[(buf >> bits) & 0xff]; }
  }
  return s;
}

/**
 * The core behind its five C functions. `exports` is what a WebAssembly instance exports, or the
 * module `wasm2js` makes from the same file: both look the same from here.
 */
export function moduleEngine(exports) {
  const x = exports;
  // The memory can grow (and its buffer be replaced) on any call: take the view each time.
  const mem = () => new Uint8Array(x.memory.buffer);
  const put = (text) => {
    const bytes = utf8Encode(text);
    const ptr = x.ofp_alloc(bytes.length);
    mem().set(bytes, ptr);
    return [ptr, bytes.length];
  };
  const take = (ptr) => {
    const m = mem();
    const len = (m[ptr] | (m[ptr + 1] << 8) | (m[ptr + 2] << 16) | (m[ptr + 3] << 24)) >>> 0;
    const text = utf8Decode(m.subarray(ptr + 4, ptr + 4 + len));
    x.ofp_free(ptr, 4 + len);
    return text;
  };
  return {
    /** A core loaded with a registry bundle (JSON text). Throws when the bundle is refused. */
    create(bundleJson) {
      const [bp, bl] = put(bundleJson);
      let core = x.ofp_core_new(bp, bl);
      x.ofp_free(bp, bl);
      if (!core) throw new Error('OFP bundle refused: ' + take(x.ofp_last_error()));
      return {
        call(request) {
          if (!core) return [];
          const [p, l] = put(JSON.stringify(request));
          const reply = JSON.parse(take(x.ofp_call(core, p, l)));
          x.ofp_free(p, l);
          if (reply.error) throw new Error('OFP: ' + reply.error);
          return reply.messages || [];
        },
        destroy() {
          if (core) x.ofp_core_free(core);
          core = 0;
        },
      };
    },
  };
}

/** The core from its WebAssembly bytes (Node, Electron, browsers). */
export function wasmEngine(wasmBytes) {
  return moduleEngine(new WebAssembly.Instance(new WebAssembly.Module(wasmBytes), {}).exports);
}

/** The four values every training app has a place for, from a values message's fields. */
export function basic(fields) {
  return {
    power: fields.power ?? 0,
    cadence: fields.cadence ?? 0,
    speed: fields.speed ?? 0,
    heartRate: fields.heart_rate ?? 0,
  };
}

/**
 * Bluetooth company ids the registry's tables match on: what a filtered scan has to let through. In numeric
 * order, so the order does not move when a table is added (a scan that can filter on one id takes the first).
 */
export function companyIdsOf(bundleJson) {
  try {
    const ids = [];
    for (const table of JSON.parse(bundleJson).tables || []) {
      for (const rule of table.match || []) {
        if (typeof rule.manufacturer_id === 'number' && !ids.includes(rule.manufacturer_id)) ids.push(rule.manufacturer_id);
      }
    }
    return ids.sort((a, b) => a - b);
  } catch {
    return [];
  }
}

/**
 * Does the core run here? Decodes a known Keiser M3i packet (187 W, 84 rpm) and times a few hundred
 * more. Worth one log line at start: on a phone the core is a large generated file, and a device in
 * range is the only other thing that would start it.
 */
export function selfTest(engine, bundle, rounds = 300) {
  try {
    let last;
    const ofp = new Ofp({ engine, bundle, tickMs: 0, on: { values: (v) => { last = v; } } });
    const packet = [0x02, 0x01, 0x06, 0x30, 0x00, 0x07, 0x48, 0x03, 0x8c, 0x05, 0xbb, 0x00, 0x2a, 0x00, 0x0c, 0x22, 0x33, 0x80, 0x0e];
    const started = Date.now();
    for (let i = 0; i < rounds; i++) ofp.advertisement({ deviceId: 'self-test', name: 'M3', manufacturerData: packet });
    const msPerPacket = (Date.now() - started) / rounds;
    ofp.destroy();
    const ok = !!last && last.basic.power === 187 && last.basic.cadence === 84;
    return { ok, power: last && last.basic.power, cadence: last && last.basic.cadence, msPerPacket };
  } catch (error) {
    return { ok: false, error: String(error) };
  }
}

/** One write the core asks for, as the app's Bluetooth wants it. */
function toWrite(w) {
  const bytes = new Uint8Array((w.data.length / 2) | 0);
  for (let i = 0; i < bytes.length; i++) bytes[i] = parseInt(w.data.substr(i * 2, 2), 16);
  return { service: w.service, characteristic: w.characteristic, bytes, withResponse: !!w.with_response };
}

export class Ofp {
  /**
   * @param {object} o
   * @param o.engine        from wasmEngine() or moduleEngine()
   * @param {string} o.bundle  the registry bundle (JSON text)
   * @param {string[]} [o.iRead]  Bluetooth services the app reads by itself (short UUIDs, e.g. '180d')
   * @param {string[]} [o.remembered]  sources the rider used before: used again as soon as heard
   * @param {object} [o.on]  { device, values, inUse, lost, silent, error }
   * @param {number} [o.minStaleMs]  wait this long before a source counts as silent (default 10 s:
   *   a phone's or computer's radio misses adverts for seconds at a time)
   * @param {number} [o.repeatMs]  repeat a source's standing values this often while it is in use
   *   (default 1 s, for apps that treat "no event" as "no data"); 0 = never
   * @param {number} [o.lostAfterMs]  give up a silent source after this long (default 60 s)
   * @param {number} [o.reofferMs]  while a device that is not in use keeps being heard, announce it
   *   again (on.device) this often, for device lists that drop what they have not seen lately; 0 = never
   * @param {number} [o.tickMs]  the timer's period (default 1 s); 0 = the app calls tick() itself
   * @param {() => number} [o.now]
   */
  constructor(o) {
    this.on = o.on || {};
    this.now = o.now || Date.now;
    this.failed = false;
    this.described = new Map();   // source id → its description
    this.inUse = new Set();
    this.offered = new Set();     // device ids whose open link OFP took (see `offer`)
    this.remembered = new Set(o.remembered || []);
    this.heard = new Map();       // source id → how well the radio hears it
    this.reofferMs = o.reofferMs || 0;
    this.companyIds = companyIdsOf(o.bundle);
    this.core = o.engine.create(o.bundle);
    this.core.call({
      op: 'configure',
      min_stale_ms: o.minStaleMs ?? 10000,
      repeat_ms: o.repeatMs ?? 1000,
      lost_after_ms: o.lostAfterMs ?? 60000,
      remembered: o.remembered || [],
      ...(o.iRead ? { handled_services: o.iRead } : {}),
    });
    const period = o.tickMs ?? 1000;
    this.timer = period > 0 ? setInterval(() => this.tick(), period) : null;
    if (this.timer && typeof this.timer.unref === 'function') this.timer.unref();
  }

  /** One failure turns OFP off: it must never take the app's Bluetooth down with it. */
  _guard(fn) {
    if (this.failed || !this.core) return;
    try {
      this._deliver(fn());
    } catch (e) {
      this.failed = true;
      if (this.timer) clearInterval(this.timer);
      for (const id of [...this.inUse]) { this.inUse.delete(id); this.on.lost && this.on.lost(id); }
      this.on.error && this.on.error(e);
    }
  }

  /**
   * How often tick() has to be called. Polls are due as often as every 200 ms; a device on an offered link is
   * talked to from tick() alone, and each of its steps waits for the next one.
   */
  get tickNeedMs() {
    return this.offered.size > 0 ? 100 : 200;
  }

  _deliver(messages) {
    for (const m of messages) {
      switch (m.type) {
        // A device that is connected to: the app's Bluetooth makes the connection and passes the
        // notifications in (see `connected`, `notification`, `disconnected`).
        case 'connect':
          // `start`: fixed bytes to write once, in order, right after subscribing (most devices: none)
          this.on.connect && this.on.connect({ id: m.source_id, deviceId: m.device_id, subscribe: m.subscribe, start: (m.start || []).map(toWrite) });
          break;
        // A device that answers only when asked: write these fixed bytes now (a table's `poll`).
        case 'write':
          this.on.write && this.on.write({ id: m.source_id, deviceId: m.device_id, ...toWrite(m.write) });
          break;
        // On an offered link the device said it is something else, or nothing: the link is the app's again.
        case 'not_this_device':
          this.offered.delete(m.device_id);
          this.on.notThisDevice && this.on.notThisDevice({ deviceId: m.device_id, answered: !!m.answered });
          break;
        case 'disconnect':
          this.offered.delete(m.device_id);
          this.on.disconnect && this.on.disconnect({ id: m.source_id, deviceId: m.device_id });
          break;
        case 'source_appeared': {
          const d = { id: m.source_id, name: m.name, table: m.table, tableVersion: m.table_version, instance: m.instance, instanceLabel: m.instance_label, fields: m.fields, connectable: !!m.connectable };
          this.described.set(d.id, d);
          this.on.device && this.on.device(d);
          break;
        }
        case 'values': {
          const now = this.now();
          let h = this.heard.get(m.source_id);
          if (!h) { h = { packets: 0, minutePackets: 0, lastAt: now, longestGapMs: 0, minuteStart: now, offeredAt: now, rssi: undefined, heartRateSeen: false }; this.heard.set(m.source_id, h); }
          if (!m.stale && !m.repeat) {
            if (h.packets > 0) h.longestGapMs = Math.max(h.longestGapMs, now - h.lastAt);
            h.packets++; h.minutePackets++; h.lastAt = now;
            if (typeof m.rssi === 'number') h.rssi = m.rssi;
            if ((m.fields.heart_rate || 0) > 0) h.heartRateSeen = true;
            // still being heard and nobody is using it: keep it in the app's device list
            if (this.reofferMs > 0 && !this.inUse.has(m.source_id) && now - h.offeredAt >= this.reofferMs) {
              h.offeredAt = now;
              const d = this.described.get(m.source_id);
              if (d && this.on.device) this.on.device(d);
            }
          }
          // once a minute for a device in use: how well the radio hears it
          if (this.inUse.has(m.source_id) && now - h.minuteStart >= 60000) {
            if (this.on.radio) this.on.radio({ id: m.source_id, packets: h.minutePackets, longestGapMs: h.longestGapMs, rssi: h.rssi });
            h.minuteStart = now; h.minutePackets = 0; h.longestGapMs = 0;
          }
          this.on.values && this.on.values({ id: m.source_id, t: m.t, fields: m.fields, basic: basic(m.fields), silent: !!m.stale, repeat: !!m.repeat, rssi: m.rssi, outOfRange: m.out_of_range || [] });
          break;
        }
        case 'source_stale':
          this.on.silent && this.on.silent(m.source_id);
          break;
        case 'source_in_use': {
          this.inUse.add(m.source_id);
          this.remembered.add(m.source_id);
          const h = this.heard.get(m.source_id);
          if (h) { h.minuteStart = this.now(); h.minutePackets = 0; h.longestGapMs = 0; }
          this.on.inUse && this.on.inUse(m.source_id, !!m.auto, this.described.get(m.source_id));
          break;
        }
        case 'source_lost':
          this.inUse.delete(m.source_id);
          this.on.lost && this.on.lost(m.source_id);
          break;
      }
    }
  }

  /**
   * Hook 2: every advertisement the app's scanner hears, before the app's own filtering.
   * `manufacturerData` is the raw manufacturer data with the 2-byte company id first, as bytes
   * (Uint8Array / Buffer) or already as hex.
   */
  advertisement(a) {
    const data = a.manufacturerData;
    const services = a.services || [];
    // nothing a table could match on
    if ((!data || data.length < 2) && !services.length && !a.name) return;
    this._guard(() => this.core.call({
      op: 'advertisement',
      device_id: a.deviceId || '',
      name: a.name || null,
      rssi: typeof a.rssi === 'number' ? Math.round(a.rssi) : null,
      manufacturer_data: !data ? '' : typeof data === 'string' ? data : toHex(data),
      services,
      now_ms: Math.round(this.now()),
    }));
  }

  /**
   * The app connected to a device by itself, found nothing there it reads, and offers the open link. True when a
   * table may know it: `on.connect` then says what to subscribe to (do not connect again), and after `connected`
   * OFP asks the device what it is. `on.device` follows when it is the one, `on.notThisDevice` when it is not.
   * Needs tick() every `tickNeedMs`, and `written` after every `on.write`: there is one write at a time.
   * @param {{deviceId: string, name?: string|null, characteristics: Array<{service: string, characteristic: string}>}} link
   */
  offer(link) {
    let taken = false;
    this._guard(() => {
      const messages = this.core.call({ op: 'discovered', device_id: link.deviceId, name: link.name || null, characteristics: link.characteristics.map((c) => ({ service: c.service, characteristic: c.characteristic })), now_ms: Math.round(this.now()) });
      taken = messages.some((m) => m.type === 'connect');
      if (taken) this.offered.add(link.deviceId);
      return messages;
    });
    return taken && !this.failed;
  }

  /** A write that `on.write` asked for is finished; `ok` false when it failed. For offered links. */
  written(deviceId, characteristic, ok) {
    this._guard(() => this.core.call({ op: 'written', device_id: deviceId, characteristic, ok: !!ok, now_ms: Math.round(this.now()) }));
  }

  /** The app connected the device and subscribed, as `on.connect` asked. */
  connected(deviceId) {
    this._guard(() => this.core.call({ op: 'connected', device_id: deviceId, now_ms: Math.round(this.now()) }));
  }

  /** The connection ended, or could not be made. The device's values read zero at once. */
  disconnected(deviceId) {
    this.offered.delete(deviceId);
    this._guard(() => this.core.call({ op: 'disconnected', device_id: deviceId, now_ms: Math.round(this.now()) }));
  }

  /** One notification from a characteristic `on.connect` asked for. `bytes`: Uint8Array, number[] or hex. */
  notification(deviceId, characteristic, bytes) {
    this._guard(() => this.core.call({ op: 'notification', device_id: deviceId, characteristic, data: typeof bytes === 'string' ? bytes : toHex(bytes), now_ms: Math.round(this.now()) }));
  }

  /** Hook 4: the rider picked this device. False when it has not been heard. */
  use(id) {
    if (this.failed || !this.core) return false;
    try {
      this._deliver(this.core.call({ op: 'use_source', source_id: id, now_ms: Math.round(this.now()) }));
      return this.inUse.has(id);
    } catch {
      return false;
    }
  }

  /** Hook 4: the rider let it go. The app also drops it from what it passes as `remembered`. */
  release(id) {
    this.inUse.delete(id);
    this.remembered.delete(id);
    this._guard(() => this.core.call({ op: 'release_source', source_id: id }));
  }

  isInUse(id) {
    return this.inUse.has(id);
  }

  /** Ids of the devices in use. */
  used() {
    return [...this.inUse];
  }

  /** The devices in range (and in use): for a device list that just opened. */
  devices(heardWithinMs = 30000) {
    if (this.failed || !this.core) return [];
    try {
      return this.core.call({ op: 'sources', now_ms: Math.round(this.now()), heard_within_ms: heardWithinMs })
        .map((m) => ({ id: m.source_id, name: m.name, table: m.table, tableVersion: m.table_version, instance: m.instance, instanceLabel: m.instance_label, fields: m.fields, connectable: !!m.connectable }));
    } catch {
      return [];
    }
  }

  /**
   * What the app's scan has to do for OFP right now. A broadcast-only device's data IS the scan:
   *  - 'in_use'   one is giving the app its numbers: scan continuously, and do not stop
   *  - 'waiting'  a remembered one has not been heard yet: a slow scan is enough to notice it
   *  - null       nothing
   */
  scanNeed() {
    if (this.failed || !this.core) return null;
    if (this.inUse.size > 0) return 'in_use';
    return this.remembered.size > 0 ? 'waiting' : null;
  }

  /** True once the device sent a heart rate above zero. A bike with no strap paired to it sends 0:
   *  offer it as a heart-rate source only when this is true, or it takes the place of a real strap. */
  hasHeartRate(id) {
    const h = this.heard.get(id);
    return !!h && h.heartRateSeen;
  }

  /** Last signal strength heard for a device, if any. */
  rssi(id) {
    const h = this.heard.get(id);
    return h ? h.rssi : undefined;
  }

  /** What `source_appeared` said about a device, if it was heard. */
  describe(id) {
    return this.described.get(id);
  }

  tick() {
    this._guard(() => this.core.call({ op: 'tick', now_ms: Math.round(this.now()) }));
  }

  destroy() {
    if (this.timer) clearInterval(this.timer);
    this.timer = null;
    try { this.core && this.core.destroy(); } catch { /* already gone */ }
    this.core = null;
  }
}
