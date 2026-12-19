"""macOS: local control send -> raw PTY echo -> draw submission, not GPU presentation."""
import argparse
import json
import math
import os
from pathlib import Path
import random
import select
import shlex
import socket
import subprocess
import sys
import tempfile
import time
import tty

BIN = Path(__file__).resolve().parents[1] / 'native/target/release/terminal-manager-native'


def workload(role):
    if role == 'echo':
        tty.setraw(0)
        print('\033[2J\033[H' + 'status abcdef0123456789 中文 🚀\r\n' * 25, end='', flush=True)
        Path('ready').touch()
        for line in sys.stdin:
            print(f'\r\033[KTM_PROBE_{int(line)}', end='', flush=True)
    else:
        start = time.monotonic()
        i = 0
        while time.monotonic() - start < 60 and not Path('stop').exists():
            print('background output 0123456789 中文 🚀\n' * 40, end='', flush=True)
            i += 1
            if i == 5:
                Path(role).touch()
            time.sleep(max(0, start + i * 0.02 - time.monotonic()))


def run(tmp, binary, count):
    app = subprocess.Popen([binary], cwd=tmp, env=dict(os.environ, TM_CONFIG_DIR=str(tmp)),
                           stderr=subprocess.PIPE, bufsize=0)

    def wait(name):
        deadline = time.monotonic() + 10
        while not (tmp / name).exists():
            if app.poll() is not None or time.monotonic() > deadline:
                raise TimeoutError(name)
            time.sleep(.02)

    def request(action, **args):
        with socket.create_connection(('127.0.0.1', endpoint['port']), timeout=10) as conn:
            data = dict(action=action, args=args, token=endpoint['token'])
            conn.sendall(json.dumps(data).encode() + b'\n')
            result = json.loads(conn.makefile('rb').readline())
            if isinstance(result, dict) and 'error' in result:
                raise RuntimeError(result)
            return result

    def launch(key, role):
        cmd = shlex.join([sys.executable, str(Path(__file__).resolve()), '--role', role])
        request('send', id=key, text='exec ' + cmd, enter=True)

    def measure(offset):
        timings = []
        rng = random.Random(42)
        for i in range(count + 5):
            time.sleep(rng.uniform(.025, .045))
            seq = offset + i
            start = time.time_ns()
            request('send', id=front, text=f'{seq}\n')
            deadline = time.monotonic() + 3
            while True:
                remaining = deadline - time.monotonic()
                if remaining <= 0 or not select.select([app.stderr], [], [], remaining)[0]:
                    raise TimeoutError('No draw event. Build with --features latency-probe')
                line = app.stderr.readline()
                if not line:
                    raise RuntimeError('app exited')
                if line.startswith(f'TM_DRAW {seq} '.encode()):
                    if i >= 5:
                        timings.append((int(line.split()[2]) - start) / 1e6)
                    break
        timings.sort()
        return {f'p{p}Ms': round(timings[math.ceil(p * count / 100) - 1], 2)
                for p in (50, 95, 99, 100)}

    try:
        wait('control.json')
        endpoint = json.loads((tmp / 'control.json').read_text())
        keys = [request('new', name=f'probe {_}', shell='/bin/sh', cwd=str(tmp))['id'] for _ in range(6)]
        front = keys.pop()
        launch(front, 'echo')
        wait('ready')
        idle = measure(0)
        for i, key in enumerate(keys):
            launch(key, f'bg{i}')
        for i in range(len(keys)):
            wait(f'bg{i}')
        busy = measure(count + 5)
        (tmp / 'stop').touch()
        for key in keys + [front]:
            request('close', id=key)
        return dict(samples=count, idle=idle, busy=busy)
    finally:
        if app.poll() is None:
            app.terminate()
        app.wait(timeout=5)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, default=BIN)
    parser.add_argument('--role', help=argparse.SUPPRESS)
    parser.add_argument('--count', type=int, default=100)
    args = parser.parse_args()
    if args.role:
        workload(args.role)
    else:
        with tempfile.TemporaryDirectory() as folder:
            print(json.dumps(run(Path(folder), args.binary.resolve(), args.count)))
