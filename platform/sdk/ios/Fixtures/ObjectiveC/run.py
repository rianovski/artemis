#!/usr/bin/env python3
"""Compile a real Objective-C consumer and exercise the Swift core over loopback HTTP."""
import json
import os
import pathlib
import subprocess
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

pinned = pathlib.Path('/Applications/Xcode-26.1.1.app/Contents/Developer')
if pinned.exists():
    os.environ['DEVELOPER_DIR'] = str(pinned)
macos_sdk = subprocess.check_output(['xcrun', '--sdk', 'macosx', '--show-sdk-path'], text=True).strip()
os.environ['SDKROOT'] = macos_sdk
SDK = pathlib.Path(__file__).resolve().parents[2]
class Collector(BaseHTTPRequestHandler):
    requests = []
    def log_message(self, *_):
        pass
    def do_POST(self):
        raw = self.rfile.read(int(self.headers['Content-Length']))
        body = json.loads(raw)
        self.requests.append((self.path, body))
        assert b'PRIVATE_SENTINEL' not in raw
        if self.path.endswith('/sessions'):
            response = {'session_id': self.headers['X-Artemis-Session-Id'],
                        'ingest_token': self.headers['Authorization'][7:], 'expires_at_ms': 253402300799000}
            status = 201
        else:
            response = {'batch_id': body['batch_id'], 'first_sequence': body['first_sequence'],
                        'last_sequence': body['first_sequence'] + len(body['events']) - 1, 'duplicate': False}
            status = 200
        data = json.dumps(response).encode()
        self.send_response(status); self.send_header('Content-Length', str(len(data))); self.end_headers(); self.wfile.write(data)

subprocess.run(['swift', 'build', '--package-path', str(SDK), '--product', 'ArtemisRUMObjC'], check=True)
with tempfile.TemporaryDirectory(prefix='artemis-objc-') as temp:
    output = pathlib.Path(temp)
    sources = sorted((SDK / 'Sources' / 'ArtemisRUM').glob('*.swift'))
    subprocess.run(['swiftc', '-emit-module', '-parse-as-library', '-module-name', 'ArtemisRUM',
                    '-emit-objc-header', '-emit-objc-header-path', str(output / 'ArtemisRUM-Swift.h'),
                    '-o', str(output / 'ArtemisRUM.swiftmodule'), *map(str, sources)], check=True)
    binary = output / 'objective-c-fixture'
    library = SDK / '.build' / 'debug'
    subprocess.run(['xcrun', 'clang', '-isysroot', macos_sdk, '-mmacosx-version-min=12.0', '-fobjc-arc', '-fmodules', '-I', temp,
                    str(SDK / 'Fixtures' / 'ObjectiveC' / 'main.m'), '-L', str(library),
                    '-lArtemisRUMObjC', '-framework', 'Foundation', '-Wl,-rpath,' + str(library), '-o', str(binary)], check=True)
    server = ThreadingHTTPServer(('127.0.0.1', 0), Collector)
    worker = threading.Thread(target=server.serve_forever, daemon=True); worker.start()
    try:
        subprocess.run([str(binary), f'http://127.0.0.1:{server.server_port}'], check=True, timeout=30)
        sessions = [body for path, body in Collector.requests if path.endswith('/sessions')]
        batches = [body for path, body in Collector.requests if path.endswith('/events')]
        assert len(sessions) == 2 and sum(len(body['events']) for body in batches) == 5
        assert [body['first_sequence'] for body in batches] == [0, 0]
    finally:
        server.shutdown(); server.server_close(); worker.join()
