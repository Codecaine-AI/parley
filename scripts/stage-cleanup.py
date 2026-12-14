#!/usr/bin/env python3
"""Build offline outside Parley's workspace; stage only pinned local artifacts.
No model download, private fixture input or inference occurs here.
"""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

MODEL = '1ed54136c9c2208a0fad4dad2ff0024f85cf15d7a79140fefa6c189451d32464'
TOKENIZER = 'd241a60d5e8f04cc1b2b3e9ef7a4921b27bf526d9f6050ab90f9267a1f9e5c66'
RUNTIME = '51c5a25a3dfafd74f62f403e6e0dc7881d97c0e627c703a4d9548c5677abc8fd'

def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()

def stage():
    contents, identity, keychain = sys.argv[1:4]
    bundle_id = sys.argv[4] if len(sys.argv) > 4 else "ai.codecaine.parley.dev"
    contents = Path(contents)
    source = Path(os.environ.get('PARLEY_CLEANUP_ASSET_DIR', Path.home() / '.local/share/parley-cleanup/v1'))
    for name, expected in [('cleanup.onnx', MODEL), ('tokenizer.json', TOKENIZER), ('libonnxruntime.1.32.0.dylib', RUNTIME)]:
        if digest(source / name) != expected:
            raise ValueError('artifact')
    repo = Path(__file__).resolve().parent.parent
    scratch = Path.home() / 'kb-scratch/parley-cleanup-build/scorer'
    scratch.mkdir(parents=True, exist_ok=True)
    for name in ['Cargo.toml', 'Cargo.lock', 'src']:
        item = repo / 'tools/cleanup-scorer' / name
        if item.is_dir():
            shutil.copytree(item, scratch / name, dirs_exist_ok=True)
        else:
            shutil.copy2(item, scratch / name)
    subprocess.run(['taskpolicy', '-c', 'utility', 'cargo', 'build', '-j', '3', '--release', '--locked', '--offline', '--manifest-path', str(scratch/'Cargo.toml')], check=True, stdout=sys.stderr)
    resource = contents / 'Resources/Cleanup/v1'
    resource.mkdir(parents=True, exist_ok=True)
    (contents/'Frameworks').mkdir(parents=True, exist_ok=True)
    (contents/'MacOS').mkdir(parents=True, exist_ok=True)
    paths = {'model': resource/'cleanup.onnx', 'tokenizer': resource/'tokenizer.json', 'runtime': contents/'Frameworks/libonnxruntime.1.32.0.dylib', 'worker': contents/'MacOS/parley-cleanup'}
    for key, name in [('model','cleanup.onnx'), ('tokenizer','tokenizer.json'), ('runtime','libonnxruntime.1.32.0.dylib')]:
        shutil.copy2(source/name, paths[key])
    shutil.copy2(scratch/'target/release/cleanup-scorer', paths['worker'])
    # Pin architecture and the local signing identity independently of the outer app seal.
    for key, identifier in [('runtime', f'{bundle_id}.cleanup.runtime'), ('worker', f'{bundle_id}.cleanup')]:
        if 'arm64' not in subprocess.check_output(['/usr/bin/file',str(paths[key])],text=True):
            raise ValueError('architecture')
        subprocess.run(['codesign','--force','--sign',identity,'--keychain',keychain,'--identifier',identifier,'--requirements',f'=designated => identifier "{identifier}" and certificate leaf = H"{identity}"',str(paths[key])], check=True, stdout=sys.stderr)
    for name in ['spec.md', 'NOTICE.md']:
        shutil.copy2(repo/'tools/cleanup-scorer'/name, resource/name)
    for name in ['LICENSE', 'ThirdPartyNotices.txt']:
        shutil.copy2(source/name, resource/name)
    manifest = {'version':1,'architecture':'arm64','runtime_version':'1.32.0','minimum_macos':'15.0','delete_threshold':'0.9784085750579834','like_threshold':'0.95','files':{k:digest(p) for k,p in paths.items()}}
    path = resource/'manifest.json'
    path.write_text(json.dumps(manifest,sort_keys=True,separators=(',',':'))+'\n')
    print(digest(path))

if __name__ == '__main__':
    try:
        stage()
    except (OSError, ValueError, subprocess.SubprocessError):
        # Remove only this stage's cleanup artifacts, including partially copied files.
        contents = Path(sys.argv[1])
        shutil.rmtree(contents / 'Resources/Cleanup', ignore_errors=True)
        for name in ['Frameworks/libonnxruntime.1.32.0.dylib', 'MacOS/parley-cleanup']:
            (contents / name).unlink(missing_ok=True)
        # No exception/path/body may contain private input. Launch remains available.
        print('Dictate cleanup unavailable; using original dictation', file=sys.stderr)
        sys.exit(0)
