"""A private CONNECT fixture for a single explicitly owned registry endpoint."""
from contextlib import contextmanager
import ipaddress
import selectors
import socket
import socketserver
import threading
import time


@contextmanager
def registry_proxy(routes):
    assert 1 <= len(routes) <= 3
    endpoints = {}
    for authority, (address, port) in routes.items():
        assert ipaddress.IPv4Address(address).is_loopback and 1024 <= port <= 65535
        assert authority.isascii() and not any(char.isspace() for char in authority)
        endpoints[authority.encode('ascii')] = (address, port)
    events = []
    active = threading.BoundedSemaphore(8)

    class Proxy(socketserver.ThreadingTCPServer):
        daemon_threads = False
        allow_reuse_address = False

    class Relay(socketserver.StreamRequestHandler):
        rbufsize = 0

        def response(self, code, reason):
            self.request.sendall(f'HTTP/1.1 {code} {reason}\r\n\r\n'.encode('ascii'))

        def handle(self):
            if not active.acquire(blocking=False):
                self.response(503, 'Busy')
                return
            try:
                self.tunnel()
            except (ConnectionError, TimeoutError):
                return
            finally:
                active.release()

        def tunnel(self):
            self.request.settimeout(3)
            first = self.rfile.readline(1025)
            if len(first) > 1024 or not first.endswith(b'\r\n'):
                self.response(400, 'Bad Request')
                return
            request = first[:-2].split(b' ')
            if (len(request) != 3 or request[0] != b'CONNECT'
                    or request[1] not in endpoints or request[2] not in (b'HTTP/1.0', b'HTTP/1.1')):
                events.append(('refused', None))
                self.response(403, 'Forbidden')
                return
            authority = request[1]
            target = endpoints[authority]
            for _ in range(24):
                header = self.rfile.readline(1025)
                if header == b'\r\n':
                    break
                if len(header) > 1024 or not header.endswith(b'\r\n') or b':' not in header:
                    self.response(400, 'Bad Request')
                    return
                key, value = header[:-2].split(b':', 1)
                if (key.lower() == b'transfer-encoding'
                        or key.lower() == b'content-length' and value.strip() != b'0'):
                    self.response(400, 'Bad Request')
                    return
            else:
                self.response(400, 'Bad Request')
                return
            # The destination comes from this fixture's listener, never from
            # an address or DNS answer supplied by a CONNECT client.
            with socket.create_connection(target, timeout=3) as upstream:
                events.append(('accepted', authority.decode('ascii')))
                self.response(200, 'Connection Established')
                upstream.settimeout(3)
                remaining = 20 * 1024 * 1024
                expiry = time.monotonic() + 15
                with selectors.DefaultSelector() as watch:
                    watch.register(self.request, selectors.EVENT_READ, upstream)
                    watch.register(upstream, selectors.EVENT_READ, self.request)
                    while remaining and (seconds := expiry - time.monotonic()) > 0:
                        ready = watch.select(seconds)
                        for binding, _ in ready:
                            payload = binding.fileobj.recv(min(16384, remaining))
                            if not payload:
                                return
                            binding.data.sendall(payload)
                            remaining -= len(payload)

    with Proxy(('127.0.0.1', 0), Relay) as server:
        worker = threading.Thread(target=server.serve_forever, kwargs={'poll_interval': 0.1})
        worker.start()
        try:
            yield server.server_address, events
        finally:
            server.shutdown()
            worker.join(timeout=4)
            assert not worker.is_alive()
