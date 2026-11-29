"""Stock Docker Engine's disposable gateway-to-SSH relay adapter."""
from contextlib import ExitStack
import http.client
import http.server
import ipaddress
import json
import re
import sys
import threading


def main():
    gateway = ipaddress.IPv4Address(sys.argv[1])
    assert gateway.is_private and not gateway.is_loopback and not gateway.is_link_local
    remote = json.loads(sys.argv[2])
    assert isinstance(remote, list) and len(remote) == 2
    workers = []
    endpoints = []

    class Server(http.server.ThreadingHTTPServer):
        daemon_threads = False
        allow_reuse_address = False

    class Handler(http.server.BaseHTTPRequestHandler):
        def setup(self):
            super().setup()
            self.connection.settimeout(4)

        def log_message(self, *_):
            pass

        def do_GET(self):
            if self.path != self.server.fixture_path:
                self.send_error(404)
                return
            engine = http.client.HTTPConnection('127.0.0.1', self.server.relay_port, timeout=4)
            try:
                engine.request('GET', self.path, headers={'Connection': 'close'})
                with engine.getresponse() as response:
                    data = response.read(129)
                    if response.status != 200 or not 0 < len(data) <= 128:
                        self.send_error(502)
                        return
                self.send_response(200)
                self.send_header('Content-Length', str(len(data)))
                self.send_header('Connection', 'close')
                self.end_headers()
                self.wfile.write(data)
            except (OSError, http.client.HTTPException):
                self.close_connection = True
            finally:
                engine.close()

    with ExitStack() as resources:
        for pair in remote:
            port, path = pair
            assert type(port) is int and 1024 <= port <= 65535
            assert re.fullmatch(r'/fixture-[0-9a-f]{24}', path)
            server = resources.enter_context(Server((str(gateway), 0), Handler))
            server.fixture_path = path
            server.relay_port = port
            thread = threading.Thread(target=server.serve_forever, kwargs={'poll_interval': 0.1})
            thread.start()
            workers.append((server, thread))
            resources.callback(server.shutdown)
            endpoints.append(server.server_port)
        print(json.dumps(endpoints), flush=True)
        # Keeping stdin open owns the lifetime. Its EOF is the cleanup request.
        sys.stdin.buffer.read(1)
    for _, thread in workers:
        thread.join(timeout=5)
        if thread.is_alive():
            raise RuntimeError('owned guest listener thread did not stop')


if __name__ == '__main__':
    main()
