// The browser uses its own Web Bluetooth implementation and an emulated radio.
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";

const artifact = readFileSync(0, "utf8").trim().split("\n").map(JSON.parse)
  .find(row => row.target?.name === "chrome" && row.executable?.endsWith(".wasm"));
if (!artifact) throw new Error("Missing Chrome test Wasm binary");
const out = join(dirname(artifact.executable), "chrome-test");
execFileSync("wasm-bindgen", ["--target", "web", "--out-dir", out, "--out-name", "check", artifact.executable]);
const puppeteer = createRequire(new URL("../target/chrome-test/package.json", import.meta.url))("puppeteer-core");
const browser = await puppeteer.launch({
  executablePath: process.env.CHROME_BIN,
  headless: true,
  pipe: true,
  args: ["--enable-experimental-web-platform-features"],
});
try {
  const page = await browser.newPage();
  page.setDefaultTimeout(12000);
  const cdp = await page.createCDPSession();
  const radio = await browser.target().createCDPSession();
  const ble = (method, params) => radio.send("BluetoothEmulation." + method, params);
  const address = "00:11:22:33:44:55";
  const serviceUuid = "0000180f-0000-1000-8000-00805f9b34fb";
  const characteristicUuid = "00002a19-0000-1000-8000-00805f9b34fb";
  const name = "blekit-test";
  await cdp.send("DeviceAccess.enable");
  await ble("enable", { state: "powered-on", leSupported: true });
  await ble("simulatePreconnectedPeripheral", { address, name, manufacturerData: [], knownServiceUuids: [serviceUuid] });
  const { serviceId } = await ble("addService", { address, serviceUuid });
  await ble("addCharacteristic", { serviceId, characteristicUuid, properties: { read: true } });
  let selected = false;
  cdp.on("DeviceAccess.deviceRequestPrompted", ({ id, devices }) => {
    const device = devices.find(d => d.id === address || d.name === name);
    if (!device || selected) return;
    selected = true;
    return cdp.send("DeviceAccess.selectPrompt", { id, deviceId: device.id });
  });
  radio.on("BluetoothEmulation.gattOperationReceived", ({ address, type }) =>
    ble("simulateGATTOperationResponse", { address, type, code: 0 }));
  radio.on("BluetoothEmulation.characteristicOperationReceived", ({ characteristicId, type }) =>
    ble("simulateCharacteristicOperationResponse", { characteristicId, type, code: 0, data: "VQ==" }));

  // Serve the compiled test in a secure local context without opening a port.
  const files = new Map([
    ["/", ["text/html", '<button>Test</button><script type="module">import init,{check} from "./check.js"; await init();document.querySelector("button").onclick=()=>check().then(()=>window.result="ok",e=>window.result=String(e));window.ready=true;</script>']],
    ["/check.js", ["text/javascript", readFileSync(join(out, "check.js"))]],
    ["/check_bg.wasm", ["application/wasm", readFileSync(join(out, "check_bg.wasm"))]],
  ]);
  await page.setRequestInterception(true);
  page.on("request", req => {
    const file = files.get(new URL(req.url()).pathname);
    return file ? req.respond({ contentType: file[0], body: file[1] }) : req.abort();
  });
  page.on("pageerror", console.error);
  await page.goto("http://localhost/");
  await page.waitForFunction(() => window.ready);
  await page.click("button");
  await page.waitForFunction(() => window.result);
  const result = await page.evaluate(() => window.result);
  if (result !== "ok") throw new Error(result);
  console.log(await browser.version(), "Web Bluetooth lifecycle passed");
} finally {
  await browser.close();
}
