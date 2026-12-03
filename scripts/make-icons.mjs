// Erzeugt App-Icon (1024px) und Tray-Icon (Template) ohne Abhängigkeiten.
import { deflateSync } from "node:zlib";
import { writeFileSync } from "node:fs";

function crc32(buf) {
  let c, crc = ~0;
  for (let n = 0; n < buf.length; n++) {
    c = (crc ^ buf[n]) & 0xff;
    for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    crc = (crc >>> 8) ^ c;
  }
  return ~crc >>> 0;
}
function chunk(type, data) {
  const len = Buffer.alloc(4); len.writeUInt32BE(data.length);
  const td = Buffer.concat([Buffer.from(type), data]);
  const crc = Buffer.alloc(4); crc.writeUInt32BE(crc32(td));
  return Buffer.concat([len, td, crc]);
}
function png(size, pixel) {
  const raw = Buffer.alloc(size * (size * 4 + 1));
  const S = 3;
  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      let r = 0, g = 0, b = 0, a = 0;
      for (let sy = 0; sy < S; sy++) for (let sx = 0; sx < S; sx++) {
        const p = pixel((x + (sx + 0.5) / S) / size, (y + (sy + 0.5) / S) / size);
        r += p[0] * p[3]; g += p[1] * p[3]; b += p[2] * p[3]; a += p[3];
      }
      const o = y * (size * 4 + 1) + 1 + x * 4;
      raw[o] = a ? r / a : 0; raw[o + 1] = a ? g / a : 0; raw[o + 2] = a ? b / a : 0;
      raw[o + 3] = (a / (S * S)) * 255;
    }
  }
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(size, 0); ihdr.writeUInt32BE(size, 4);
  ihdr[8] = 8; ihdr[9] = 6;
  return Buffer.concat([
    Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]),
    chunk("IHDR", ihdr), chunk("IDAT", deflateSync(raw)), chunk("IEND", Buffer.alloc(0)),
  ]);
}
// Abgerundete Balken (Kapseln), zentriert um (0.5, 0.5)
const heights = [0.14, 0.3, 0.46, 0.3, 0.14];
function inBars(x, y, scale, barW, gap) {
  const total = heights.length * barW + (heights.length - 1) * gap;
  for (let i = 0; i < heights.length; i++) {
    const cx = 0.5 - total / 2 + barW / 2 + i * (barW + gap);
    const h = heights[i] * scale, r = barW / 2;
    const dy = Math.max(Math.abs(y - 0.5) - (h / 2 - r), 0);
    if (Math.hypot(x - cx, dy) <= r) return true;
  }
  return false;
}
const squircle = (x, y, half) => Math.pow(Math.abs(x - 0.5) / half, 5) + Math.pow(Math.abs(y - 0.5) / half, 5) <= 1;

writeFileSync(new URL("../src-tauri/app-icon.png", import.meta.url), png(1024, (x, y) => {
  if (!squircle(x, y, 0.4)) return [0, 0, 0, 0];
  if (inBars(x, y, 1, 0.06, 0.045)) return [255, 255, 255, 1];
  return [14, 14, 16, 1];
}));
writeFileSync(new URL("../src-tauri/icons/tray.png", import.meta.url), png(44, (x, y) =>
  inBars(x, y, 1.7, 0.1, 0.075) ? [0, 0, 0, 1] : [0, 0, 0, 0]));
