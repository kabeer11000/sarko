// MessagePorts across arenas (service workers): the port stays where it is, and each end
// relays through the engine. Shared by sw_client.js and sw_global.js (prepended to both).
var __sarkoPorts = (send, C) => {
  const ports = new Map();
  const relay = (id, port) => {
    ports.set(id, port);
    port.onmessage = (e) => { const { s, bytes } = C.pack(e.data); send({ t: 'port', port: id, data: s, bytes: latin1(bytes) }); };
  };
  const latin1 = (b) => { let s = ''; if (b) for (let i = 0; i < b.length; i += 8192) s += String.fromCharCode.apply(null, b.subarray(i, i + 8192)); return s; };
  const bytesOf = (s) => Uint8Array.from(s || '', (c) => c.charCodeAt(0));
  return {
    latin1,
    bytesOf,
    // postMessage(message, transfer | { transfer }): the command's data, bytes and ports.
    pack(message, options) {
      const list = options === undefined || options === null ? [] : Array.from(typeof options[Symbol.iterator] === 'function' ? options : options.transfer || []);
      const moved = list.filter((x) => x instanceof MessagePort);
      const { s, bytes } = C.pack(message, moved);
      const ids = moved.map((p) => { const id = crypto.randomUUID(); relay(id, p); return id; });
      for (const b of list) if (b instanceof ArrayBuffer) b.transfer();
      return { data: s, bytes: latin1(bytes), ports: ids };
    },
    // The other side of `pack`: the value and its ports.
    unpack(m) {
      const out = (m.ports || []).map((id) => { const c = new MessageChannel(); relay(id, c.port2); return c.port1; });
      return { data: C.unpack(m.data, bytesOf(m.bytes), out), ports: out };
    },
    deliver(m) {
      const port = ports.get(m.port);
      if (port) port.postMessage(C.unpack(m.data, bytesOf(m.bytes), []));
    },
  };
};
