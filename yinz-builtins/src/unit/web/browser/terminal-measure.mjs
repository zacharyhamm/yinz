// Run from measure_terminal_output. The outer base64 is only for passing the
// opaque binary messages over stdin. Unpack it before starting any timers.
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { firefox } from 'playwright';

const samples = JSON.parse(readFileSync(0, 'utf8'));
const browser = await firefox.launch({ firefoxUserPrefs: { 'privacy.reduceTimerPrecision': false } });
try {
  const page = await browser.newPage();
  await page.route('**/*', route => {
    const path = new URL(route.request().url()).pathname;
    return path === '/' ? route.fulfill({ contentType: 'text/html', body: '<!doctype html>' })
      : route.fulfill({ contentType: 'text/javascript', path: join(process.argv[2], path) });
  });
  await page.goto('https://terminal.invalid/');
  console.log('Firefox', browser.version(), 'text then binary, microseconds per workload');
  for (const sample of samples) {
    const results = await page.evaluate(async ({ size, messages, encode_us }) => {
      const { decodeBinaryFrame } = await import('/views/term.js');
      const { Terminal } = await import('/vendor/xterm.mjs');
      const bytes = s => Uint8Array.from(atob(s), c => c.charCodeAt(0));
      const wire = [messages.map(([text]) => text), messages.map(([, data]) => bytes(data).buffer)];
      const decode = (message, i) => {
        if (typeof message !== 'string') return decodeBinaryFrame(message, i === 0).terminal;
        const { terminal } = JSON.parse(message);
        terminal.data = bytes(terminal.data);
        return terminal;
      };
      const median = values => values.sort((a, b) => a - b)[Math.floor(values.length / 2)];
      const results = wire.map((parts, format) => {
        let data = 0, total = 0, framing = 0, raw = 0;
        for (const [i, part] of parts.entries()) {
          const frame = decode(part, i);
          if (frame.data.some(byte => byte !== 120)) throw Error('corrupt data');
          raw += frame.data.length;
          data += format ? frame.data.length : JSON.parse(part).terminal.data.length;
          const length = format ? part.byteLength : new TextEncoder().encode(part).length;
          total += length;
          // Estimate for one unmasked, uncompressed server frame per message.
          framing += length < 126 ? 2 : length < 65536 ? 4 : 10;
        }
        if (raw !== size) throw Error('wrong byte count');
        const prefix = format * 4 * parts.length;
        return { raw, data, metadata: total - data - prefix, prefix, total, framing,
          encode_us: encode_us[format], decode_us: [], apply_us: [] };
      });
      const repeats = size <= 1024 ? 8192 : 256;
      for (let round = 0; round < 10; round++) {
        for (const format of round % 2 ? [1, 0] : [0, 1]) {
          const parts = wire[format];
          let count = 0;
          const start = performance.now();
          for (let j = 0; j < repeats; j++) {
            for (let i = 0; i < parts.length; i++) count += decode(parts[i], i).data.length;
          }
          const elapsed = performance.now() - start;
          if (count !== size * repeats) throw Error('wrong decoded size');
          if (round) results[format].decode_us.push(elapsed * 1000 / repeats);
          // A fresh parser per sample, outside the timer. Include decode,
          // reset/resize and all sequential writes through the last callback.
          const term = new Terminal({ cols: 80, rows: 24, scrollback: 2000 });
          const begin = performance.now();
          for (let i = 0; i < parts.length; i++) {
            const frame = decode(parts[i], i);
            if (frame.snapshot) {
              term.reset();
              term.resize(frame.cols, frame.rows);
            }
            if (frame.data.length) await new Promise(done => term.write(frame.data, done));
          }
          if (round) results[format].apply_us.push((performance.now() - begin) * 1000);
          term.dispose();
        }
      }
      return results.map(r => ({ ...r, decode_us: median(r.decode_us), apply_us: median(r.apply_us) }));
    }, sample);
    console.log(JSON.stringify(results));
  }
} finally {
  await browser.close();
}
