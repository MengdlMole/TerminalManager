"""Measure native app CPU while a real foreground PTY repaints at 50 or 25 Hz (macOS)."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

BIN = Path(__file__).resolve().parents[1] / 'native/target/release'
FRAMES = 200
INTERVAL = 0.02


def phases(sync):
    return ('sync',) if sync else ('status', 'scroll')


def workload(sync):
    # Fixed-size TUI. Keep the bulk of the screen unchanged as a status row updates,
    # then scroll fresh log rows through the same area.
    def line(n):
        return f'\033[36m{n:06}\033[0m | test_worker: iterating input files /project/src/module_{n % 100:02}.rs   中文 🚀'

    for phase in phases(sync):
        print('\033[2J\033[H' + '\n'.join(line(n) for n in range(27)), flush=True)
        time.sleep(0.6)
        Path(phase).touch()
        start = time.monotonic()
        # Spread a 25 Hz synchronized frame over four separate PTY writes.
        interval = 2 * INTERVAL if sync else INTERVAL
        for n in range(FRAMES):
            if sync:
                for i, fragment in enumerate(('\033[?2026h\r', f'Processing {n:03}', ' 中文 🚀', ' done\033[?2026l')):
                    time.sleep(max(0, start + (n + i / 4) * interval - time.monotonic()))
                    print(fragment, end='', flush=True)
            elif phase == 'status':
                print(f'\r\033[32mProcessing {n:03}/{FRAMES} ...\033[0m', end='', flush=True)
            else:
                print(line(n + 27), flush=True)
            time.sleep(max(0, start + (n + 1) * interval - time.monotonic()))
        Path(phase + '.done').touch()
        time.sleep(0.3)
    print('completed_render_probe', flush=True)


def sample(pid):
    rss, stamp = subprocess.check_output(['ps', '-p', str(pid), '-o', 'rss=,time='], text=True).split()
    minutes, seconds = stamp.split(':')
    return int(rss) / 1024, int(minutes) * 60 + float(seconds)


def measure(tmp, binary, sync):
    import shlex
    env = dict(os.environ, TM_CONFIG_DIR=str(tmp))
    app = subprocess.Popen([binary], cwd=tmp, env=env)

    def cli(*args):
        return json.loads(subprocess.check_output([BIN / 'tmctl', *args], env=env, cwd=tmp,
                                                  timeout=15, stderr=subprocess.PIPE))

    def wait(name):
        deadline = time.monotonic() + 15
        while not (tmp / name).exists():
            if app.poll() is not None or time.monotonic() > deadline:
                raise RuntimeError(f'Waiting for {name} failed')
            time.sleep(0.01)
    try:
        wait('control.json')
        key = cli('new', '--shell', '/bin/sh')['id']
        time.sleep(0.6)
        state = cli('list')[0]
        result = {'cols': state['cols'], 'rows': state['rows']}
        command = shlex.join([sys.executable, str(Path(__file__).resolve()), '--workload'])
        if sync:
            command += ' --sync'
        cli('send', key, command, '--enter')
        for phase in phases(sync):
            wait(phase)
            _, before = sample(app.pid)
            start = time.monotonic()
            wait(phase + '.done')
            rss, after = sample(app.pid)
            result[phase] = dict(cpuPercent=round(100 * (after - before) / (time.monotonic() - start), 2),
                                 rssMiB=round(rss, 2))
        time.sleep(0.6)
        assert 'completed_render_probe' in cli('read', key)['text']
        cli('close', key)
        return result
    finally:
        if app.poll() is None:
            app.terminate()
        app.wait(timeout=5)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, default=BIN / 'terminal-manager-native')
    parser.add_argument('--workload', action='store_true', help=argparse.SUPPRESS)
    parser.add_argument('--sync', action='store_true', help='25 Hz synchronized updates, 4 writes per frame')
    args = parser.parse_args()
    if args.workload:
        workload(args.sync)
    else:
        with tempfile.TemporaryDirectory() as directory:
            print(json.dumps(measure(Path(directory), args.binary.resolve(), args.sync)))
