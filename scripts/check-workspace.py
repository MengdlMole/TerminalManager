"""macOS bundle recovery smoke test. Only touches a temporary workspace."""
from contextlib import contextmanager
from concurrent.futures import ThreadPoolExecutor
import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time

BIN = Path(__file__).resolve().parents[1] / 'native/target/release'
APP = BIN / 'Terminal Manager Native.app/Contents/MacOS/terminal-manager-native'


@contextmanager
def launch(tmp):
    env = dict(os.environ, TM_CONFIG_DIR=str(tmp))
    app = subprocess.Popen([APP], env=env, cwd=tmp)

    def cli(*args):
        data = subprocess.check_output([BIN / 'tmctl', *args], env=env, cwd=tmp,
                                       timeout=15, stderr=subprocess.PIPE)
        return json.loads(data)

    try:
        deadline = time.monotonic() + 12
        while time.monotonic() < deadline:
            if app.poll() is not None:
                raise RuntimeError('app exited')
            try:
                cli('list')
                break
            except subprocess.CalledProcessError:
                time.sleep(.1)
        else:
            raise TimeoutError('control endpoint unavailable')
        yield cli
    finally:
        # Force an unclean exit, leaving the old endpoint on disk.
        if app.poll() is None:
            app.kill()
        app.wait(timeout=5)


def check_conflicts(tmp):
    primary = tmp / 'workspace.json'
    with launch(tmp) as cli:
        def expect_error(*args):
            try:
                cli(*args)
            except subprocess.CalledProcessError:
                return
            raise AssertionError(f'{args[0]} unexpectedly succeeded')

        for _ in range(2):
            expect_error('new', '--name', 'bad', '--cwd', str(tmp / 'missing'), '--shell', '/bin/sh')
        assert cli('list') == [] and not primary.exists()
        key = cli('new', '--name', 'alive', '--shell', '/bin/sh')['id']
        before, = cli('list')
        original = primary.read_bytes()
        external = original + b'\n'
        primary.write_bytes(external)
        expect_error('rename', key, 'changed')
        expect_error('group', key, 'other')
        expect_error('tag', key, 'failed')
        expect_error('close', key)
        after, = cli('list')
        for field in ['name', 'group', 'tags', 'id', 'pid', 'active']:
            assert after[field] == before[field], field
        assert after['status'] == 'running' and primary.read_bytes() == external
        cli('send', key, "printf 'still_%s\\n' alive", '--enter')
        deadline = time.monotonic() + 5
        while 'still_alive' not in cli('read', key)['text']:
            if time.monotonic() >= deadline:
                raise TimeoutError('shell no longer responds after failed close')
            time.sleep(.05)
        primary.write_bytes(original)
        cli('close', key)
        assert cli('list') == [] and not json.loads(primary.read_bytes())['terminals']
    print('PASS failed creation retries, rollback, live shell after rejected close, successful retry')


def check(tmp):
    primary = tmp / 'workspace.json'
    backup = tmp / 'workspace.json.bak'
    with launch(tmp) as cli:
        key = cli('new', '--name', '原始名称', '--shell', '/bin/sh', '--cwd', str(tmp),
                  '--group', '开发', '--tags', 'api,local')['id']
        cli('send', key, "printf 'output_marker_%s\\n' 123", '--enter')
        deadline = time.monotonic() + 5
        while 'output_marker_123' not in cli('read', key)['text']:
            if time.monotonic() >= deadline:
                raise TimeoutError('shell output unavailable')
            time.sleep(.05)
        cli('stop', key)
        cli('rename', key, '重命名')
        assert 'output_marker_123' not in primary.read_text() + backup.read_text()
    with launch(tmp) as cli:
        item, = cli('list')
        assert item['name'] == '重命名' and item['status'] == 'stopped'
    previous = backup.read_bytes()
    primary.write_bytes(b'{"version":1,')
    with launch(tmp) as cli:
        item, = cli('list')
        assert item['id'] == key and item['status'] == 'stopped'
        assert item['name'] == '原始名称' and item['tags'] == ['api', 'local']
        assert item['group'] == '开发' and item['cwd'] == str(tmp)
        try:
            cli('rename', key, 'blocked')
        except subprocess.CalledProcessError:
            pass
        else:
            raise AssertionError('preview allowed a persistent mutation')
        assert cli('list')[0]['name'] == '原始名称'
    assert primary.read_bytes() == b'{"version":1,' and backup.read_bytes() == previous
    print('PASS unclean restart, isolated backup preview, stopped shells, protected files')


def check_parallel(tmp):
    with launch(tmp) as cli, ThreadPoolExecutor(max_workers=6) as clients:
        def create(i):
            return cli('new', '--name', f'parallel-{i}', '--shell', '/bin/sh')['id']

        def cycle(key):
            cli('stop', key)
            cli('start', key)
            cli('send', key, f"printf 'live_%s\\n' {key}", '--enter')
            deadline = time.monotonic() + 5
            while f'live_{key}' not in cli('read', key)['text']:
                if time.monotonic() >= deadline:
                    raise TimeoutError(f'missing output for {key}')
                time.sleep(.03)

        keys = list(clients.map(create, range(12)))
        assert len(set(keys)) == 12
        list(clients.map(cycle, keys))
        rows = cli('list')
        assert {row['id'] for row in rows} == set(keys)
        assert all(row['status'] == 'running' for row in rows)
        assert len({row['pid'] for row in rows}) == len(keys)
        list(clients.map(lambda key: cli('close', key), keys))
        assert not cli('list')
        assert not json.loads((tmp / 'workspace.json').read_bytes())['terminals']
    print('PASS 6 concurrent CLI clients, 12 independent shell restarts, output and cleanup')


def check_focus(tmp, require_foreground):
    with launch(tmp) as cli:
        def wait_for(key, text):
            deadline = time.monotonic() + 5
            while text not in cli('read', key)['text']:
                if time.monotonic() >= deadline:
                    raise TimeoutError(f"focus probe missing {text}, tail {cli('read', key)['text'][-125:]!r}")
                time.sleep(.03)

        a, b = [cli('new', '--name', name, '--shell', '/bin/sh')['id'] for name in ('a', 'b')]
        cli('focus', a)
        time.sleep(.3)
        deadline = time.monotonic() + 60
        while require_foreground and not any(row['focused'] and row['id'] == a for row in cli('list')):
            if time.monotonic() >= deadline:
                raise TimeoutError('Test window needs OS keyboard focus')
            time.sleep(.2)
        # A locked session can select the row but cannot grant keyboard focus.
        try:
            reply = cli('focus', a, '--wait')
            assert reply == {'id': a, 'ok': True, 'focused': True}
            focused = True
        except subprocess.CalledProcessError as exc:
            if require_foreground or '未获得键盘焦点' not in exc.stderr.decode():
                raise
            focused = False
        rows = cli('list')
        assert rows[0]['active'] and rows[0]['focused'] == focused
        count = 7 if focused else 1
        # Only an active OS window should send the two three-byte focus events.
        for key in (a, b):
            cli('send', key, r"stty raw -echo min 0 time 20; printf '\033[?1004h\r\nprobe_%s' ON; "
                f"dd bs=1 count={count} 2>/dev/null | od -An -tx1 | tr -d '[:space:]'; "
                r"printf '\033[?1004l\r\n'; stty sane", '--enter')
            wait_for(key, 'probe_ON')

        def verify(selected):
            rows = cli('list')
            for row in rows:
                active = row['id'] == selected
                assert row['active'] == active and row['focused'] == (focused and active), row
                assert row['focusReporting'], row

        verify(a)
        for key in (b, b, a):
            if focused:
                assert cli('focus', key, '--wait')['focused']
            else:
                cli('focus', key)
            verify(key)
        for key, reports in [(a, '1b5b4f1b5b49'), (b, '1b5b491b5b4f')]:
            expected = (reports if focused else '') + '21'
            cli('send', key, '!')
            wait_for(key, 'probe_ON' + expected)
        for key in (a, b):
            cli('close', key)
    print('PASS raw PTY focus order and duplicate focus suppression' if focused else
          'PASS background selections did not inject PTY bytes (foreground not exercised)')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--focus', action='store_true', help='also bring the test window to the front and verify PTY focus events')
    parser.add_argument('--check-focus-state', action='store_true', help='check focus reporting in the available OS window state')
    args = parser.parse_args()
    if args.focus or args.check_focus_state:
        with tempfile.TemporaryDirectory() as directory:
            check_focus(Path(directory), args.focus)
    with tempfile.TemporaryDirectory() as directory:
        check(Path(directory))
    with tempfile.TemporaryDirectory() as directory:
        check_conflicts(Path(directory))
    with tempfile.TemporaryDirectory() as directory:
        check_parallel(Path(directory))
