import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { readFileSync } from 'node:fs';
import { TerminalIO } from '../src/terminal-io';
import { configureWidth } from '../src/terminal-width';

const { Terminal } = createRequire(import.meta.url)('@xterm/xterm');
const samples = readFileSync(new URL('./wrap.txt', import.meta.url), 'utf8').trim().split(/\r?\n/);

for (const sample of samples) {
  test('wrap to row 5 after ten columns: ' + sample, async () => {
    const term = new Terminal({ cols: 10, rows: 8, allowProposedApi: true });
    try {
      configureWidth(term);
      const bytes = new TextEncoder().encode('\x1b[4;1H' + sample);
      for (let i = 0; i < bytes.length; i += 3) {
        await new Promise<void>(done => term.write(bytes.slice(i, i + 3), done));
      }
      const buffer = term.buffer.active;
      assert.equal(buffer.getLine(4).translateToString(true), 'A');
      assert.deepEqual([buffer.cursorX, buffer.cursorY], [1, 4]);
    } finally { term.dispose(); }
  });
}

test('coalesce sizes at startup and while resize is in flight', async () => {
  const sizes: number[] = [];
  const gate = Promise.withResolvers<void>();
  const io = new TerminalIO(async () => {}, async size => {
    sizes.push(size.cols);
    await gate.promise;
  }, assert.fail);
  const resize = (cols: number) => io.requestSize({ cols, rows: 30 });
  resize(90); resize(91);
  io.start();
  resize(92); resize(93);
  assert.deepEqual(sizes, [91]);
  gate.resolve();
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(sizes, [91, 93]);
  io.close();
  resize(94);
  assert.deepEqual(sizes, [91, 93]);
});

test('CLI cannot interrupt a paste and UTF-16 pairs stay together', async () => {
  const writes: string[] = [];
  const io = new TerminalIO(async data => { writes.push(data); }, async () => {}, assert.fail);
  const prefix = 'a'.repeat(16383);
  io.input(prefix + '🚀end');
  const sent = io.send('cli');
  assert.deepEqual(writes, []);
  io.start();
  await sent;
  assert.deepEqual(writes, [prefix, '🚀end', 'cli']);
});

test('closing during startup cancels pending writes', async () => {
  const io = new TerminalIO(async () => assert.fail(), async () => {}, assert.fail);
  const sent = io.send('never');
  io.close();
  io.start();
  await assert.rejects(sent, /已结束/);
});
