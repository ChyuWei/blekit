// cargo test --locked --target wasm32-unknown-unknown --test web --no-run --message-format=json | node tests/web.cjs
// Read Cargo's JSON output so the test always uses the artifact just built.
const assert = require("node:assert/strict");
const { execFileSync } = require("node:child_process");
const { getEventListeners } = require("node:events");
const { readFileSync } = require("node:fs");
const { dirname, join } = require("node:path");

const artifact = readFileSync(0, "utf8").trim().split("\n")
  .map(line => JSON.parse(line))
  .find(row => row.target?.name === "web" && row.executable?.endsWith(".wasm"));
assert(artifact, "Missing WebAssembly test binary");
const out = join(dirname(artifact.executable), "web-mock");
execFileSync("wasm-bindgen", [
  "--target", "nodejs", "--out-dir", out, "--out-name", "webcheck", artifact.executable,
]);

global.Window = class Window {};
Object.setPrototypeOf(globalThis, Window.prototype);
global.window = globalThis;
let state;
let starts = 0;
let stops = 0;
const writes = [];
const uuid = i => "0000000" + i + "-0000-1000-8000-00805f9b34fb";

global.BluetoothRemoteGATTCharacteristic = class extends EventTarget {
  uuid = uuid(2);
  properties = { read: true, write: false, writeWithoutResponse: true, notify: true, indicate: false };
  async startNotifications() {
    if (state === "pending") return new Promise(() => {});
    starts++;
    return this;
  }
  async stopNotifications() {
    stops++;
    assert.equal(getEventListeners(this, "characteristicvaluechanged").length, 0);
    if (state === "stop-error") throw new DOMException("stop failed", "NetworkError");
    return this;
  }
  async readValue() {
    if (state === "timeout") throw new DOMException("expired", "TimeoutError");
    if (state === "unsupported") throw new DOMException("unsupported", "NotSupportedError");
    return new DataView(Uint8Array.of(0, 10, 20, 0).buffer, 1, 2);
  }
  async writeValueWithResponse(bytes) { writes.push(["with", ...bytes]); }
  async writeValueWithoutResponse(bytes) { writes.push(["without", ...bytes]); }
};
const ch = new BluetoothRemoteGATTCharacteristic();
global.BluetoothRemoteGATTService = class {
  constructor(id = uuid(1)) { this.uuid = id; }
  async getCharacteristics() {
    if (this.uuid === uuid(1) && state.startsWith("lose-chars")) {
      lose();
      if (state === "lose-chars-error") throw new DOMException("lost", "NetworkError");
    }
    return [ch];
  }
  async getCharacteristic(id) {
    if (id !== uuid(2)) throw new DOMException("absent", "NotFoundError");
    return ch;
  }
};
global.BluetoothRemoteGATTServer = class {
  connected = false;
  async connect() {
    if (state === "pending") return new Promise(() => {});
    this.connected = true;
    return this;
  }
  disconnect() {
    this.connected = false;
    dev.dispatchEvent(new Event("gattserverdisconnected"));
  }
  async getPrimaryServices() {
    if (state === "lose-services") {
      lose();
      return [];
    }
    return [new BluetoothRemoteGATTService(uuid(3)), new BluetoothRemoteGATTService()];
  }
  async getPrimaryService(id) {
    assert.equal(id, uuid(1));
    return new BluetoothRemoteGATTService();
  }
};
global.BluetoothDevice = class extends EventTarget {
  gatt = new BluetoothRemoteGATTServer();
};
const dev = new BluetoothDevice();
global.mode = s => {
  if (state === "pending") {
    assert.equal(getEventListeners(ch, "characteristicvaluechanged").length, 0);
    assert.equal(getEventListeners(dev, "gattserverdisconnected").length, Number(dev.gatt.connected));
  }
  state = s;
};
global.lose = () => {
  dev.gatt.disconnect();
  assert.equal(getEventListeners(ch, "characteristicvaluechanged").length, 0);
};
global.emit = n => {
  ch.value = new DataView(Uint8Array.of(n).buffer);
  ch.dispatchEvent(new Event("characteristicvaluechanged"));
};
navigator.bluetooth = {
  async requestDevice(opts) {
    assert.deepEqual(opts, {
      filters: [{ services: [uuid(1)], namePrefix: "ABC" }],
      optionalServices: [uuid(2)],
    });
    if (state === "cancel") throw new DOMException("cancel", "NotFoundError");
    return dev;
  },
};

let done = false;
require(join(out, "webcheck.js")).run().then(() => {
  assert.equal(starts, 3);
  assert.equal(stops, 2);
  assert.deepEqual(writes, [["with", 4, 5], ["without", 4, 5]]);
  assert.equal(getEventListeners(dev, "gattserverdisconnected").length, 0);
  assert.equal(getEventListeners(ch, "characteristicvaluechanged").length, 0);
  assert(!dev.gatt.connected);
  done = true;
  console.log("Web Bluetooth mock passed");
});
process.on("beforeExit", () => assert(done, "Web test stopped with a pending promise"));
