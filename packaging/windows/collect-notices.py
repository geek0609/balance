"""Collect the notice files for the release build and its bundled Rust crates."""

from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import time
import urllib.error
import urllib.request

def command(*args):
    return subprocess.check_output(args, text=True, encoding='utf-8').strip()

cargo = json.loads(command(
    'cargo', 'metadata', '--locked', '--format-version', '1',
    '--features', 'windows-updater', '--filter-platform', 'x86_64-pc-windows-msvc',
))
packages = {package['id']: package for package in cargo['packages']}
nodes = {node['id']: node for node in cargo['resolve']['nodes']}
root = cargo['resolve']['root']
pending = [root]
runtime_graph = set()
while pending:
    current = pending.pop()
    if current in runtime_graph:
        continue
    runtime_graph.add(current)
    pending.extend(
        dependency['pkg']
        for dependency in nodes[current]['deps']
        if any(entry['kind'] is None for entry in dependency['dep_kinds'])
    )

names = ('license', 'licence', 'copying', 'copyright', 'notice', 'unlicense')
upstreams = {
    'asn1-rs-impl': ('rusticata/asn1-rs', ('LICENSE-APACHE', 'LICENSE-MIT')),
    'clipboard-win': ('DoumanAsh/clipboard-win', ('LICENSE',)),
    'profiling': ('aclysma/profiling', ('LICENSE-APACHE', 'LICENSE-MIT')),
}

# These name the MIT licence in Cargo.toml and publish no copy of it.
mit_without_text = {'adobe-cmap-parser', 'pdf-extract', 'qrcodegen', 'type1-encoding-parser'}
MIT = '''MIT License

Copyright (c) {holders}

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
'''

def fetch_at_revision(repository, revision, filename):
    url = f'https://raw.githubusercontent.com/{repository}/{revision}/{filename}'
    attempts = 5
    for attempt in range(1, attempts + 1):
        try:
            with urllib.request.urlopen(url, timeout=20) as response:
                return response.read()
        except (urllib.error.URLError, TimeoutError) as error:
            # A missing file stays missing; a busy server may answer later.
            code = getattr(error, 'code', None)
            lasting = code is not None and code < 500 and code != 429
            if lasting or attempt == attempts:
                raise
            time.sleep(2 ** attempt)

def collect(package):
    name, version = package['name'], package['version']
    source = Path(package['manifest_path']).parent
    prefix = f'licenses/{name}-{version}/'
    notices = {
        path.name: path.read_bytes()
        for path in sorted(source.iterdir())
        if path.is_file() and path.name.lower().startswith(names)
    }
    if package['license_file']:
        path = source / package['license_file']
        notices[path.name] = path.read_bytes()
    if name == 'epaint_default_fonts':
        notices.update({
            f'fonts/{path.name}': path.read_bytes()
            for path in sorted((source / 'fonts').glob('*.txt'))
        })
    if name == 'libsqlite3-sys':
        notices['sqlcipher/LICENSE'] = (source / 'sqlcipher' / 'LICENSE').read_bytes()
    if not notices and name in mit_without_text and package['license'] == 'MIT':
        holders = ', '.join(author.split(' <')[0] for author in package['authors'])
        notices['LICENSE'] = MIT.format(holders=holders).encode('utf-8')
    if not any('/' not in file for file in notices):
        if package['repository'].startswith('https://github.com/emilk/egui'):
            repository, files = ('emilk/egui', ('LICENSE-APACHE', 'LICENSE-MIT'))
        else:
            repository, files = upstreams[name]
        revision = json.loads((source / '.cargo_vcs_info.json').read_bytes())['git']['sha1']
        notices.update({
            file: fetch_at_revision(repository, revision, file)
            for file in files
        })
    if not notices:
        raise SystemExit(f'No license files for {name}')
    return {
        prefix + name: contents
        for name, contents in notices.items()
    }

dependencies = sorted(
    (packages[key] for key in runtime_graph if key != root),
    key=lambda p: (p['name'], p['version']),
)
with ThreadPoolExecutor(max_workers=8) as pool:
    dependency_files = {
        filename: contents
        for notices in pool.map(collect, dependencies)
        for filename, contents in notices.items()
    }

toolchain = command('rustc', '-vV')
revision = next(line.split(': ', 1)[1] for line in toolchain.splitlines()
                if line.startswith('commit-hash: '))
for file in ('COPYRIGHT', 'LICENSE-APACHE', 'LICENSE-MIT'):
    dependency_files[f'licenses/rust/{file}'] = fetch_at_revision('rust-lang/rust', revision, file)

index = '\n'.join(
    f"{p['name']} {p['version']}  {p['license']}  {p['repository'] or 'https://crates.io/crates/' + p['name']}"
    for p in dependencies
)
dependency_files['licenses/INDEX.txt'] = ('Windows build dependency notices\n\n' + index + '\n').encode('utf-8')

destination = Path(sys.argv[1])
for relative_path, contents in dependency_files.items():
    path = destination / relative_path
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(contents)
