import { configureWidth } from './terminal-width';
import { Channel, invoke } from '@tauri-apps/api/core';
import { Terminal } from '@xterm/xterm';
import { FitAddon } from '@xterm/addon-fit';
import { SearchAddon } from '@xterm/addon-search';
import '@xterm/xterm/css/xterm.css';
import { TerminalIO } from './terminal-io';

type Status = 'starting' | 'running' | 'exited' | 'error';
export interface Runtime {
  runId: string;
  terminal: Terminal; fit: FitAddon; search: SearchAddon; host: HTMLDivElement;
  status: Status; pid?: number; unread: boolean; bell: boolean; exitCode?: number;
  channel: Channel<ArrayBuffer | number[]>; ackBytes: number; ackTimer?: ReturnType<typeof setTimeout>;
  io: TerminalIO; disposed: boolean;
}

interface RuntimeOptions {
  fontSize: number;
  scrollback: number;
  windowsBuild?: number;
  active(): boolean;
  changed(): void;
  isManagerShortcut(event: KeyboardEvent): boolean;
  notify(error: unknown): void;
}

export function createRuntime(area: HTMLElement, options: RuntimeOptions): Runtime {
  const { notify } = options;
  const host = document.createElement('div'); host.className = 'terminal-host'; host.hidden = !options.active(); area.append(host);
  const terminal = new Terminal({
    ...(options.windowsBuild ? { windowsPty: { backend: 'conpty' as const, buildNumber: options.windowsBuild } } : {}),
    cursorBlink: false, fontSize: options.fontSize,
    fontFamily: '"SFMono-Regular", Consolas, "Liberation Mono", Menlo, monospace',
    scrollback: options.scrollback, allowProposedApi: true,
    theme: { background: '#151719', foreground: '#dedfdf', cursor: '#a6dab5', selectionBackground: '#42554a',
      black: '#303538', red: '#e58d8d', green: '#a6dab5', yellow: '#dfc58d', blue: '#92b9e5', magenta: '#c6a2de', cyan: '#8ccfd0', white: '#dedfdf', brightBlack: '#7e888e' },
  });
  configureWidth(terminal);
  const fit = new FitAddon(); const search = new SearchAddon(); terminal.loadAddon(fit); terminal.loadAddon(search); terminal.open(host);
  const channel = new Channel<ArrayBuffer | number[]>();
  const runId = crypto.randomUUID();
  const io = new TerminalIO(
    data => invoke('write_terminal', { id: runId, data }),
    size => invoke('resize_terminal', { id: runId, ...size }),
    notify,
  );
  const runtime: Runtime = { runId, terminal, fit, search, host, channel, status: 'starting', unread: false, bell: false, ackBytes: 0, io, disposed: false };
  const acknowledge = () => {
    clearTimeout(runtime.ackTimer); runtime.ackTimer = undefined;
    const bytes = runtime.ackBytes; runtime.ackBytes = 0;
    if (bytes && !runtime.disposed) void invoke('ack_output', { id: runtime.runId, bytes }).catch(notify);
  };
  channel.onmessage = data => {
    if (runtime.disposed) return;
    const bytes = new Uint8Array(data);
    terminal.write(bytes, () => {
      runtime.ackBytes += bytes.byteLength;
      if (runtime.ackBytes >= 65536) acknowledge();
      else if (!runtime.ackTimer) runtime.ackTimer = setTimeout(acknowledge, 16);
    });
    if (!options.active() && !runtime.unread) { runtime.unread = true; options.changed(); }
  };
  terminal.onData(data => io.input(data));
  terminal.onResize(size => io.requestSize(size));
  terminal.onBell(() => { runtime.bell = true; options.changed(); });
  terminal.attachCustomKeyEventHandler(event => {
    if (event.type !== 'keydown' || event.isComposing || event.keyCode === 229) return true;
    if (event.shiftKey && event.key === 'Enter' && !event.ctrlKey && !event.metaKey && !event.altKey) {
      event.preventDefault(); io.input('\n'); return false;
    }
    if (event.ctrlKey && event.shiftKey && !event.altKey && event.code === 'KeyC') {
      event.preventDefault(); void navigator.clipboard.writeText(terminal.getSelection()).catch(notify); return false;
    }
    if (event.ctrlKey && event.shiftKey && !event.altKey && event.code === 'KeyV') {
      event.preventDefault(); void navigator.clipboard.readText().then(text => terminal.paste(text)).catch(notify); return false;
    }
    return !options.isManagerShortcut(event);
  });
  return runtime;
}

export function disposeRuntime(runtime: Runtime): void {
  runtime.disposed = true;
  runtime.io.close();
  runtime.channel.onmessage = () => {};
  clearTimeout(runtime.ackTimer);
  runtime.terminal.dispose();
  runtime.host.remove();
}
