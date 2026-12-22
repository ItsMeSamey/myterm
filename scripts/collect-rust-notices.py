#!/usr/bin/env python3
"""Build-only: copy pinned Cargo dependency notices into an Arch package."""
import json, pathlib, shutil, subprocess, sys
dest=pathlib.Path(sys.argv[1]); dest.mkdir(parents=True,exist_ok=True)
metadata=json.loads(subprocess.check_output(["cargo","metadata","--offline","--locked","--format-version","1"],text=True))
inventory=[]
for package in sorted(metadata["packages"],key=lambda p:(p["name"],p["version"])):
    if not package.get("source"):continue
    source=pathlib.Path(package["manifest_path"]).parent
    target=dest/(package["name"]+"-"+package["version"])
    notices=sorted(x for x in source.iterdir() if x.is_file() and x.name.upper().startswith(("LICENSE","COPYING","NOTICE")))
    if notices:
        target.mkdir(exist_ok=True)
        for file in notices:shutil.copyfile(file,target/file.name)
    inventory.append(f"{package['name']} {package['version']}: {package.get('license') or 'unspecified'}; notices: {', '.join(x.name for x in notices) or 'no root notice file'}")
(dest/"inventory.txt").write_text("\n".join(inventory)+"\n")
