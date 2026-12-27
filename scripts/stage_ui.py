#!/usr/bin/python3
"""Compatibility entry point for the exact MyTerm shared UI selection."""
import argparse
import os
from pathlib import Path
import runpy
import tarfile

ROOT = Path(__file__).resolve().parent.parent

if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument('--lock', type=Path, default=ROOT/'ui.lock')
    parser.add_argument('--archive', type=Path, default=os.getenv('SMALLTHINGZ_UI_ARCHIVE'))
    parser.add_argument('--cache', type=Path, default=ROOT/'.tmp/ui-cache')
    parser.add_argument('--selection', type=Path, default=ROOT/'ui.headers.sha256')
    parser.add_argument('--stage-lock', type=Path)
    parser.add_argument('--helper', type=Path, default=os.getenv('SMALLTHINGZ_UI_HELPER'))
    args = parser.parse_args()
    try:
        # The small app-owned bootstrap verifies the pinned raw helper before
        # executing it. No archive member is executable.
        run = runpy.run_path(str(ROOT/'scripts/stage_ui_bootstrap.py'))['run']
        print(run(args.lock, args.stage_lock or args.lock.with_name('ui.stage.lock'),
                  args.selection, args.cache,
                  'archive-manifest-v1', 'myterm-ui-sources-v2', args.archive, args.helper))
    except (OSError, ValueError, EOFError, tarfile.TarError) as exc:
        parser.error(str(exc))
