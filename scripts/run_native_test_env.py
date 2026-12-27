#!/usr/bin/python3
"""Run the independently pinned shared native test environment helper."""
import os
from pathlib import Path
import re
import runpy
import sys

ROOT = Path(__file__).resolve().parent.parent
# Use the same reviewed bounded regular-file checks as the UI stager.
BOOTSTRAP = runpy.run_path(str(ROOT/'scripts/stage_ui_bootstrap.py'))
read_regular = BOOTSTRAP['read_regular']
require = BOOTSTRAP['require']
sha = BOOTSTRAP['sha']


def verified_helper(lock=ROOT/'ui.test.lock', helper=None):
    pin = re.fullmatch(rb'_ui_test_commit=([a-f0-9]{40})\n'
                       rb'_ui_test_helper_sha256=([a-f0-9]{64})\n',
                       read_regular(lock, 145, True))
    require(pin is not None, 'expected exact ui.test.lock')
    digest = pin.group(2).decode('ascii')
    helper = helper or os.getenv('SMALLTHINGZ_UI_TEST_HELPER') or (
        ROOT/f'smallthingz-native-test-env-{digest}.py')
    source = read_regular(helper, 64*1024)
    require(sha(source) == digest, 'UI native test helper SHA-256 mismatch')
    return source


def main():
    try:
        source = verified_helper()
    except (OSError, ValueError) as error:
        print(f'Native test helper: {error}', file=sys.stderr)
        return 2
    # No archive member or path selected by the caller is executed directly.
    module = {'__name__': 'verified_smallthingz_native_test_env'}
    exec(compile(source, '<verified SmallThingz native_test_env.py>', 'exec'), module)
    module['main']()  # The verified helper execs the fixture with its exact env.
    return 0


if __name__ == '__main__':
    sys.exit(main())
