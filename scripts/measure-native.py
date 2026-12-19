"""macOS acceptance run. Uses only scratch workspaces and local /bin/sh processes."""
import argparse
import json
import os
from pathlib import Path
import platform
import subprocess
import sys
import tempfile
import time

BIN = Path(__file__).resolve().parents[1] / 'native/target/release'


def sample(pid):
    fields = subprocess.check_output(['ps', '-p', str(pid), '-o', 'rss=,time='], text=True).split()
    minutes, secs = fields[1].split(':')
    return int(fields[0]) / 1024, int(minutes) * 60 + float(secs)


def measure(app, count, label):
    time.sleep(1)
    _, cpu = sample(app.pid)
    start = time.monotonic()
    time.sleep(3)
    rss, end = sample(app.pid)
    result = dict(terminals=count, state=label, rssMiB=round(rss, 2),
                  cpuPercent=round((end - cpu) * 100 / (time.monotonic() - start), 2))
    threads = subprocess.check_output(['ps', '-M', '-p', str(app.pid)], text=True)
    result['threads'] = len(threads.strip().splitlines()) - 1
    descriptors = subprocess.check_output(['lsof', '-nP', '-a', '-p', str(app.pid), '-Ff'], text=True)
    result['openFds'] = sum(line.startswith('f') and line[1:].isdigit()
                            for line in descriptors.splitlines())
    print(result, file=sys.stderr, flush=True)
    return result


def run(tmp, cycles):
    env = dict(os.environ, TM_CONFIG_DIR=tmp)
    app = subprocess.Popen([BIN / 'terminal-manager-native'], env=env, cwd=tmp)
    results = []

    def cli(*args):
        return json.loads(subprocess.check_output([BIN / 'tmctl', *args], env=env,
                                                  cwd=tmp, timeout=16, stderr=subprocess.PIPE))

    def marker(key, expected):
        return expected in cli('read', key, '--lines', '10')['text']

    try:
        for _ in range(100):
            time.sleep(0.1)
            if app.poll() is not None:
                raise RuntimeError('App exited')
            try:
                if cli('list') == []:
                    break
            except subprocess.CalledProcessError:
                pass
        else:
            raise TimeoutError('Native app did not start')
        keys = []
        for count in (0, 1, 10, 30):
            while len(keys) < count:
                keys.append(cli('new', '--name', f'Shell {len(keys)}', '--shell', '/bin/sh')['id'])
            results.append(measure(app, count, 'idle'))
            if count == 10:
                for key in keys[:5]:
                    cli('send', key, "awk 'BEGIN {for(i=1;i<=20000;i++) print i, \"任务数据\"; print \"done_\", 20000}'", '--enter')
                cli('send', keys[-1], "printf 'foreground_%s\\n' '中文🚀'", '--enter')
                deadline = time.monotonic() + 30
                while not (marker(keys[-1], 'foreground_中文🚀') and
                           all(marker(key, 'done_ 20000') for key in keys[:5])):
                    if time.monotonic() > deadline:
                        raise TimeoutError('Output stalled')
                    time.sleep(0.05)
                cli('focus', keys[0])
                assert cli('list')[0]['active']
                cli('stop', keys[0])
                state = cli('list')
                assert state[0]['status'] == 'stopped' and state[1]['status'] == 'running'
                cli('start', keys[0])
                cli('send', keys[0], "printf 'restart_%s\\n' ready", '--enter')
                deadline = time.monotonic() + 5
                while not marker(keys[0], 'restart_ready'):
                    if time.monotonic() > deadline:
                        raise TimeoutError('Lost the first command after restart')
                    time.sleep(0.05)
                assert cli('list')[0]['status'] == 'running'
                results.append(measure(app, count, 'after five concurrent 20k-line jobs'))
        for key in keys:
            cli('close', key)
        assert cli('list') == []
        assert json.loads((Path(tmp) / 'workspace.json').read_text())['terminals'] == []
        results.append(measure(app, 0, 'after closing all terminals'))
        for cycle in range(1, cycles + 1):
            keys = [cli('new', '--name', str(i), '--shell', '/bin/sh')['id'] for i in range(10)]
            for key in keys[:5]:
                cli('send', key, "awk 'BEGIN {for(i=1;i<=20000;i++) print i, \"任务数据\"; print \"end_\", 20000}'", '--enter')
            deadline = time.monotonic() + 30
            while not all(marker(key, 'end_ 20000') for key in keys[:5]):
                if time.monotonic() > deadline:
                    raise TimeoutError('Repeated output stalled')
                time.sleep(0.05)
            for key in keys:
                cli('close', key)
            assert not cli('list')
            results.append(measure(app, 0, f'after extra cycle {cycle} (10 shells, 100k lines)'))
        return dict(platform=platform.platform(), scope='native process only, excludes shells',
                    window='1180x760 initial, font 14, 3000 history rows', sampleSeconds=3, measurements=results)
    finally:
        if app.poll() is None:
            app.terminate()
        app.wait(timeout=5)


if __name__ == '__main__':
    if platform.system() != 'Darwin':
        raise SystemExit('This RSS sampler requires macOS')
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--cycles', type=int, default=3, help='additional create/output/close cycles')
    args = parser.parse_args()
    if args.cycles < 0:
        parser.error('--cycles must be non-negative')
    with tempfile.TemporaryDirectory() as directory:
        print(json.dumps(run(directory, args.cycles), indent=2))
