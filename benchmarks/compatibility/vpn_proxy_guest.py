"""Expose only the three owned SSH-backed HTTP ports in the stock test VM."""
from contextlib import ExitStack
import ipaddress
import json
import select
import socket
import socketserver
import sys
import threading
import time


class Relay(socketserver.ThreadingTCPServer):
    daemon_threads = False
    allow_reuse_address = False
    request_queue_size = 4

    def __init__(self, gateway, port):
        self.origin = port
        self.slots = threading.BoundedSemaphore(4)
        super().__init__((gateway, 0), Stream)

    def process_request(self, request, client_address):
        if not self.slots.acquire(blocking=False):
            self.shutdown_request(request)
            return
        try:
            super().process_request(request, client_address)
        except BaseException:
            self.slots.release()
            raise

    def process_request_thread(self, request, client_address):
        try:
            super().process_request_thread(request, client_address)
        finally:
            self.slots.release()


class Stream(socketserver.BaseRequestHandler):
    def handle(self):
        self.request.settimeout(2)
        try:
            with socket.create_connection(('127.0.0.1', self.server.origin), timeout=2) as remote:
                deadline = time.monotonic() + 5
                channels = {self.request: remote, remote: self.request}
                while channels and time.monotonic() < deadline:
                    readable, _, _ = select.select(list(channels), [], [], .2)
                    for source in readable:
                        target = channels[source]
                        data = source.recv(8192)
                        if data:
                            target.sendall(data)
                        else:
                            target.shutdown(socket.SHUT_WR)
                            del channels[source]
        except OSError:
            return


def main():
    gateway = ipaddress.IPv4Address(sys.argv[1])
    assert gateway.is_private and not gateway.is_loopback and not gateway.is_link_local
    ports = json.loads(sys.argv[2])
    assert type(ports) is list and len(ports) == len(set(ports)) == 3
    assert all(type(port) is int and 1024 <= port <= 65535 for port in ports)
    with ExitStack() as resources:
        servers, threads = [], []
        for origin in ports:
            server = resources.enter_context(Relay(str(gateway), origin))
            worker = threading.Thread(target=server.serve_forever, kwargs={'poll_interval': .1})
            worker.start()
            resources.callback(server.shutdown)
            servers.append(server.server_address[1])
            threads.append(worker)
        print(json.dumps(servers), flush=True)
        sys.stdin.buffer.read(1)
    for worker in threads:
        worker.join(timeout=3)
        if worker.is_alive():
            raise RuntimeError('owned VPN relay thread did not exit')


if __name__ == '__main__':
    main()
