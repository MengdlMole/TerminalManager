export interface Size { cols: number; rows: number }

// One queue per PTY. A paste is one operation, even if it needs several IPC writes.
export class TerminalIO {
  private ready!: () => void;
  private tail = new Promise<void>(resolve => { this.ready = resolve; });
  private running = false;
  private closed = false;
  private resizing = false;
  private pending?: Size;

  constructor(
    private readonly write: (data: string) => Promise<void>,
    private readonly resize: (size: Size) => Promise<void>,
    private readonly report: (error: unknown) => void,
  ) {}

  start(): void {
    if (this.closed) return;
    this.running = true;
    this.ready();
    void this.syncSize();
  }

  close(): void {
    this.closed = true;
    this.pending = undefined;
    this.ready();
  }

  send(data: string): Promise<void> {
    const done = this.tail.then(async () => {
      for (let i = 0; i < data.length;) {
        if (this.closed) throw new Error('终端已结束');
        let end = Math.min(i + 16384, data.length);
        if (end < data.length && /[\uD800-\uDBFF]/.test(data[end - 1])) end--;
        await this.write(data.slice(i, end));
        i = end;
      }
    });
    this.tail = done.catch(() => {});
    return done;
  }

  input(data: string): void {
    void this.send(data).catch(error => { if (!this.closed) this.report(error); });
  }

  requestSize(size: Size): void {
    if (this.closed) return;
    this.pending = size;
    void this.syncSize();
  }

  // A slow resize must never overwrite the final dimensions after a drag.
  private async syncSize(): Promise<void> {
    if (!this.running || this.resizing) return;
    this.resizing = true;
    try {
      while (this.pending) {
        const next = this.pending;
        this.pending = undefined;
        try { await this.resize(next); }
        catch (error) { if (!this.closed) this.report(error); }
      }
    } finally { this.resizing = false; }
  }
}
