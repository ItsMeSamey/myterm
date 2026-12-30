#!/usr/bin/python3
"""Exercise the actual consumer CLI, exact legacy key and private cache."""
import hashlib
import io
import os
from pathlib import Path
import stat
import subprocess
import sys
import tarfile
import tempfile

APP = Path(__file__).resolve().parent.parent
commit = '1'*40


def sha(data):
    return hashlib.sha256(data).hexdigest()


def archive(path, entries):
    with tarfile.open(path, 'w:gz') as tar:
        for name, data in entries.items():
            item = tarfile.TarInfo(f'ui-{commit}/{name}')
            item.size = len(data)
            tar.addfile(item, io.BytesIO(data))


stage_pin = dict(line.split('=', 1) for line in (APP/'ui.stage.lock').read_text().splitlines())
helper_digest = stage_pin['_ui_helper_sha256']
source = Path(os.getenv('SMALLTHINGZ_UI_HELPER') or APP/f'smallthingz-stage-{helper_digest}.py')
with source.open('rb') as stream:
    helper_data = stream.read(128*1024+1)
assert len(helper_data) <= 128*1024 and sha(helper_data) == helper_digest
manifest = (APP/'ui.headers.sha256').read_bytes()
assert sha(manifest) == stage_pin['_ui_selection_sha256']
names = {line.split('  ', 1)[1] for line in manifest.decode('ascii').splitlines()}
# Keep this exact fixture closure in sync with the pinned source manifest.
assert len(names) == len(manifest.splitlines()) == 30

with tempfile.TemporaryDirectory(prefix='myterm-ui-selection-') as tmp:
    root = Path(tmp)
    entries = {name: name.encode() for name in names}
    included = {'scripts/stage_ui.py': helper_data, 'unrelated/app.cpp': b'unrelated'}
    bundle = root/'bundle.tar.gz'
    helper = root/'helper.py'
    helper.write_bytes(helper_data)
    lock = root/'ui.lock'
    stage_lock = root/'ui.stage.lock'
    selection = root/'headers.sha256'
    cache = root/'cache'

    def write_archive(files):
        archive(bundle, files | included)
        digest = sha(bundle.read_bytes())
        lock.write_text(f'_ui_commit={commit}\n_ui_sha256={digest}\n')
        return digest

    digest = write_archive(entries)
    valid = ''.join(f'{sha(entries[name])}  {name}\n' for name in sorted(entries)).encode()
    selection.write_bytes(valid)
    stage_lock.write_text(f'_ui_helper_sha256={helper_digest}\n_ui_selection_sha256={sha(valid)}\n')

    command = [sys.executable, '-I', '-B', str(APP/'scripts/stage_ui.py'),
               '--lock', str(lock), '--archive', str(bundle),
               '--cache', str(cache), '--selection', str(selection)]
    environment = dict(os.environ, SMALLTHINGZ_UI_HELPER=str(helper))

    def run(fail=False, extra=()):
        result = subprocess.run(command + list(extra), env=environment, text=True,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        if fail:
            assert result.returncode != 0 and not result.stdout, result
            return
        assert result.returncode == 0, result.stderr
        return Path(result.stdout.strip())

    staged = run()
    identity = sha(b'myterm-ui-sources-v2\0'+digest.encode()+b'\0'+valid)
    assert staged == cache.absolute()/identity
    assert {str(p.relative_to(staged)) for p in staged.rglob('*') if p.is_file()} == names

    def snapshot():
        result = []
        for name in sorted(entries):
            path = staged/name
            info = path.stat()
            assert stat.S_IMODE(info.st_mode) == 0o644 and info.st_nlink == 1
            assert path.read_bytes() == entries[name]
            result.append((name, info.st_ino, info.st_mtime_ns))
        return result

    before = snapshot()
    assert run(extra=('--helper', str(helper), '--stage-lock', str(stage_lock))) == staged
    assert snapshot() == before
    selection.write_bytes(valid.splitlines()[0]+b'\n')
    run(fail=True)
    selection.write_bytes(valid)
    helper.write_bytes(helper_data+b'wrong-digest')
    run(fail=True)
    helper.write_bytes(helper_data)
    original = bundle.read_bytes()
    bundle.write_bytes(original+b'wrong-digest')
    run(fail=True)
    write_archive(entries | {sorted(entries)[0]: b'wrong-content'})
    run(fail=True)
    bundle.write_bytes(original)
    lock.write_text(f'_ui_commit={commit}\n_ui_sha256={digest}\n')
    assert snapshot() == before
    # A restrictive historical cache must be rejected, not chmodded.
    target = staged/sorted(entries)[0]
    target.chmod(0o600)
    info = target.stat()
    run(fail=True)
    after = target.stat()
    assert stat.S_IMODE(after.st_mode) == 0o600
    assert (after.st_ino, after.st_mtime_ns) == (info.st_ino, info.st_mtime_ns)
    assert target.read_bytes() == entries[sorted(entries)[0]]

print('PASS exact MyTerm shared source selection, historical key, warm cache and pinned-input rejection')
