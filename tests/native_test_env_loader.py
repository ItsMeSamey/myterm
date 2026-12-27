#!/usr/bin/python3
"""Pure consumer loader assertions; never start Qt, a bus or a fixture process."""
import contextlib
import io
import os
from pathlib import Path
import runpy
import tempfile
from unittest.mock import patch

ROOT = Path(__file__).resolve().parent.parent
loader = runpy.run_path(str(ROOT/'scripts/run_native_test_env.py'))
verified_helper = loader['verified_helper']
main = loader['main']
source = verified_helper()
assert source  # Actual supplied, separately verified helper, not a substitute.


def rejected(call):
    try:
        call()
    except (OSError, ValueError):
        return
    raise AssertionError('invalid native test input admitted')


with tempfile.TemporaryDirectory(prefix='tt-') as tmp:
    root = Path(tmp)
    lock = root/'test.lock'
    lock.write_bytes((ROOT/'ui.test.lock').read_bytes())
    helper = root/'helper.py'
    helper.write_bytes(source)
    assert verified_helper(lock, helper) == source
    alias = root/'alias.lock'
    alias.symlink_to(lock)
    rejected(lambda: verified_helper(alias, helper))
    lock.write_bytes(lock.read_bytes()+b'\n')
    rejected(lambda: verified_helper(lock, helper))
    lock.write_bytes((ROOT/'ui.test.lock').read_bytes())
    helper.write_bytes(b'raise RuntimeError("unverified helper executed")\n')
    with patch.dict(os.environ, SMALLTHINGZ_UI_TEST_HELPER=str(helper)), \
         contextlib.redirect_stderr(io.StringIO()):
        assert main() == 2  # Digest failure precedes compilation/execution.
    helper.write_bytes(source)
    assert verified_helper(lock, helper) == source

    # Exercise the real wrapper CLI and the exact pinned helper main, but
    # intercept execve: this only inspects the resulting environment/argv.
    # As in the real runner, the private short root may contain fixture inputs.
    private = root
    argv = ['run_native_test_env.py', '--root', str(private), '--profile',
            'term-private-bus', '--', '/inputs/pane-lifetime']
    inherited = {'SMALLTHINGZ_UI_TEST_HELPER': str(helper), 'DISPLAY': 'host',
                 'DBUS_SESSION_BUS_ADDRESS': 'host', 'LD_PRELOAD': 'host',
                 'MYTERM_PRIVATE_TEST_BUS': 'host', 'HOME': 'host'}
    with patch.dict(os.environ, inherited), patch('sys.argv', argv), \
         patch('os.execve') as execute:
        assert main() == 0
    execute.assert_called_once()
    executable, actual_argv, env = execute.call_args.args
    assert executable == '/usr/bin/dbus-run-session'
    assert actual_argv == [executable, '--', '/inputs/pane-lifetime']
    assert env['MYTERM_PRIVATE_TEST_BUS'] == '1'
    assert env['QT_QPA_PLATFORM'] == 'offscreen'
    assert env['HOME'] == str(private/'home')
    assert env['TMPDIR'] == str(private/'tmp')
    assert env['DBUS_SYSTEM_BUS_ADDRESS'] == 'unix:path='+str(private/'runtime/no-system-bus')
    assert not ({'DISPLAY','WAYLAND_DISPLAY','LD_PRELOAD','SMALLTHINGZ_UI_TEST_HELPER'} & env.keys())
    for name in ('home','tmp','runtime','config','cache','data','state'):
        assert (private/name).stat().st_mode & 0o777 == 0o700

print('PASS pinned native test helper loader, rejected bad inputs, exact private bus argv/environment')
