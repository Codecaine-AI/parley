#!/usr/bin/env python3
"""Run offline parity and sample only its cleanup child's resident/physical memory.
Usage: python3 tools/cleanup-replay/measure.py PRIVATE_FIXTURE_DIR APP_CONTENTS
Output never includes fixture text. The scorer must be the signed staged binary.
"""
import json
import os
from pathlib import Path
import subprocess
import sys

repo = Path(__file__).resolve().parents[2]
process = subprocess.Popen([str(repo / 'scripts/verify-cleanup.sh'), *sys.argv[1:]], stdout=subprocess.PIPE, stdin=subprocess.PIPE, text=True, env={**os.environ, "PARLEY_REPLAY_MEMORY": "1"})
try:
    for line in process.stdout:
        row = json.loads(line)
        print(json.dumps(row), flush=True)
        # verify-cleanup execs replay, so the scorer is its only persistent child.
        rows = subprocess.check_output(['ps', '-axo', 'pid,ppid,rss,comm'], text=True).splitlines()[1:]
        workers = [r.split(None, 3) for r in rows if len(r.split(None, 3)) == 4]
        workers = [r for r in workers if int(r[1]) == process.pid and r[3].endswith('/parley-cleanup')]
        if not workers:
            process.stdin.write("\n")
            process.stdin.flush()
            continue
        memory = {'phase': row.get('split', row.get('synthetic_minutes', 'cold')), 'cleanup_processes': len(workers), 'rss_bytes': sum(int(r[2]) * 1024 for r in workers)}
        physical = peak = 0
        for worker in workers:
            report = subprocess.check_output(['footprint', '-p', worker[0], '-f', 'bytes', '--noCategories'], text=True)
            for entry in report.splitlines():
                bits = entry.split()
                if bits and bits[0] == 'phys_footprint:':
                    physical += int(bits[1])
                elif bits and bits[0] == 'phys_footprint_peak:':
                    peak += int(bits[1])
        memory.update(physical_bytes=physical, peak_physical_bytes=peak)
        print(json.dumps({'memory': memory}), flush=True)
        process.stdin.write('\n')
        process.stdin.flush()
    raise SystemExit(process.wait())
finally:
    if process.poll() is None:
        process.terminate()
        process.wait()
