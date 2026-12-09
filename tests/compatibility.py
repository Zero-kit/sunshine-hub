"""Exercise the Hub over HTTP with a simulated Sunshine host and a persistent volume."""

import argparse
import base64
from concurrent.futures import ThreadPoolExecutor
import contextlib
import hashlib
import hmac
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import time
from urllib.parse import parse_qs, urlencode, urlsplit


STATIC = Path(__file__).resolve().parents[1] / "static"
HOST_ID = "fixture-id"
PAIR_ID = "0123456789abcdef0123456789abcdef"
GATEWAY_PAIR_ID = "1123456789abcdef0123456789abcdef"
GATEWAY_CLIENT_ID = "27aa1285-78dc-4db1-bf45-f2dfd7ca3f4a"
REPAIRED_CLIENT_ID = "289732e6-e076-4b39-a821-80c7dfcf0c12"
REPLACEMENT_CLIENT_ID = "4b4245e8-fd14-4c9e-87da-e61384521778"
WEB_PAIR = f"/api/hosts/{HOST_ID}/web-stream/pair"
WEB_APPS = f"/api/hosts/{HOST_ID}/web-stream/apps"
PAIR_PATH = f"/api/hosts/{HOST_ID}/pairings"
SETTINGS = f"/api/hosts/{HOST_ID}/pairing-settings"
AUTH = "Basic " + base64.b64encode(b"sunshine:fixture-password").decode()


def certificate(directory, name):
    key = directory / f"{name}.key"
    cert = directory / f"{name}.pem"
    subprocess.run(
        ["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes",
         "-keyout", key, "-out", cert, "-days", "1", "-subj", "/CN=Sunshine fixture"],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True,
    )
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(cert, key)
    fingerprint = hashlib.sha256(ssl.PEM_cert_to_DER_cert(cert.read_text())).hexdigest()
    return context, fingerprint


class Fixture(BaseHTTPRequestHandler):
    def respond(self, body, status=200, headers=None):
        if isinstance(body, dict):
            body = json.dumps(body).encode()
        self.send_response(status)
        for name, value in (headers or {}).items():
            self.send_header(name, value)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if self.path == "/serverinfo":
            # Sunshine can omit HttpsPort. Hub derives it from the HTTP port.
            return self.respond(b'<root status_code="200"><hostname>Sunshine fixture</hostname>'
                                b'<uniqueid>fixture-id</uniqueid><state>'
                                + getattr(self.server, "stream_state", b"SUNSHINE_SERVER_FREE")
                                + b'</state><currentgame>'
                                + str(getattr(self.server, "current_game", 123)).encode()
                                + b'</currentgame></root>')
        self.server.requests.append((self.command, self.path, self.headers.get("Authorization")))
        if self.path == "/api/pin" and not self.server.initialized:
            return self.respond(b"", 307, {"Location": "/welcome"})
        if self.headers.get("Authorization") != AUTH:
            return self.respond({}, 401)
        if urlsplit(self.path).path == "/api/browse":
            if getattr(self.server, "cursor_browse_failed", False):
                return self.respond({}, 503)
            parent = parse_qs(urlsplit(self.path).query)["path"][0]
            if "\\SunshineHubCursor-" in parent:
                binaries = []
                if getattr(self.server, "cursor_binary_present", True):
                    binaries.append({"type": "file", "name": "cursor-v2.exe"})
                if getattr(self.server, "cursor_legacy_present", False):
                    binaries.append({"type": "file", "name": "cursor.exe"})
                return self.respond({"path": parent, "entries": binaries})
            return self.respond({"path": parent, "entries": getattr(self.server, "cursor_reports", [])})
        if self.path == "/api/apps":
            return self.respond({"apps": self.server.apps, "env": {"TEST": "keep"}})
        if self.path == "/api/config":
            return self.respond({"status": True, "version": "fixture", "platform": "windows",
                                 **self.server.stream_config})
        if self.path == "/api/clients/list":
            if getattr(self.server, "client_list_failures", 0) > 0:
                self.server.client_list_failures -= 1
                return self.respond({}, 503)
            return self.respond({"named_certs": self.server.clients})
        if self.path == "/api/logs":
            if getattr(self.server, "stream_log_failures", 0) > 0:
                self.server.stream_log_failures -= 1
                return self.respond(b"", 503)
            return self.respond(getattr(self.server, "stream_log", b""))
        if self.path != "/api/pin":
            return self.respond({}, 404)
        rows = [{"id": PAIR_ID, "name": "Moonlight fixture", "address": "10.0.0.2"},
                {"id": "invalid"}]
        if getattr(self.server, "gateway_request", False):
            rows.append({"id": GATEWAY_PAIR_ID, "name": "roth"})
        self.respond({"pairings": rows})

    def do_POST(self):
        self.server.requests.append((self.command, self.path, self.headers.get("Authorization")))
        if self.path == "/api/password":
            if self.server.initialized:
                return self.respond({}, 401)
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            self.server.initialized = body == {"newUsername": "sunshine",
                                              "newPassword": "fixture-password",
                                              "confirmNewPassword": "fixture-password"}
            return self.respond({"status": self.server.initialized})
        if self.headers.get("Authorization") != AUTH:
            return self.respond({}, 401)
        if self.path == "/api/restart":
            if getattr(self.server, "drop_restart_response", False):
                self.close_connection = True
                return
            return self.respond(b"")
        if self.path == "/api/apps/close":
            if getattr(self.server, "close_failures", 0) > 0:
                self.server.close_failures -= 1
                return self.respond({}, 503)
            self.server.on_close_app()
            return self.respond({"status": True})
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.path == "/api/apps":
            if body["name"] == getattr(self.server, "reject_cursor_app", None):
                return self.respond({"status": False})
            index = body.pop("index")
            if index == -1:
                self.server.apps.append(body)
            else:
                self.server.apps[index] = body
            self.server.apps.sort(key=lambda app: app["name"])
            return self.respond({"status": True})
        if self.path == "/api/config":
            self.server.stream_config = body
            return self.respond({"status": True})
        if self.path != "/api/pin":
            return self.respond({}, 404)
        if body.get("pairing_id") == GATEWAY_PAIR_ID:
            approved = body.get("pin") == "0007" and self.server.gateway_request
            if approved:
                identity = (GATEWAY_CLIENT_ID, REPAIRED_CLIENT_ID, REPLACEMENT_CLIENT_ID)[
                    self.server.gateway_add_count - 1]
                self.server.clients.append({"uuid": identity, "name": body["name"], "enabled": True})
                self.server.gateway_request = False
                self.server.gateway_approved.set()
            return self.respond({"status": approved})
        self.respond({"status": body == {"pairing_id": PAIR_ID, "pin": "0042", "name": "Living room"}})

    def do_DELETE(self):
        self.server.requests.append((self.command, self.path, self.headers.get("Authorization")))
        if self.headers.get("Authorization") != AUTH:
            return self.respond({}, 401)
        if self.path.startswith("/api/apps/"):
            self.server.apps.pop(int(self.path.rsplit("/", 1)[1]))
            return self.respond({"status": True})
        self.respond({}, 404)

    def log_message(self, *_):
        pass


class GatewayFixture(Fixture):
    protocol_version = "HTTP/1.1"

    def detail(self, host_id):
        return {"host_id": host_id, "unique_id": HOST_ID, "address": self.server.addresses[host_id],
                "http_port": 47989,
                "paired": "Paired" if self.server.sunshine.gateway_approved.is_set() else "NotPaired"}

    def do_GET(self):
        route = urlsplit(self.path).path
        if route == "/watch/api/hosts":
            hosts = [{"host_id": host_id} for host_id in self.server.addresses]
            return self.respond(json.dumps({"hosts": hosts}).encode() + b"\n")
        if route == "/watch/api/host":
            host_id = int(parse_qs(urlsplit(self.path).query)["host_id"][0])
            if host_id not in self.server.addresses:
                return self.respond(b"host not found", 404)
            if host_id == getattr(self.server, "rejected_host", None):
                return self.respond({"code": "gateway_pairing_required"}, 409)
            return self.respond({"host": self.detail(host_id)})
        if route == "/watch/api/role":
            return self.respond({"role": "fixture"}) if self.server.ready else self.respond({}, 503)
        if route == "/watch/api/apps":
            if getattr(self.server, "reject_apps", False):
                return self.respond({"code": "gateway_pairing_required"}, 409)
            return self.respond({"apps": [{"title": "Desktop", "app_id": 123},
                                          {"title": "Fixture Game", "app_id": 456}]})
        if route == "/watch/api/host/stream/web_socket":
            key = self.headers["Sec-WebSocket-Key"]
            accept = base64.b64encode(hashlib.sha1((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode()).digest())
            self.send_response(101)
            self.send_header("Upgrade", "websocket")
            self.send_header("Connection", "Upgrade")
            self.send_header("Sec-WebSocket-Accept", accept.decode())
            self.end_headers()
            if getattr(self.server, "hold_socket", False):
                assert not urlsplit(self.path).query
                self.connection.settimeout(18)
                if not self.connection.recv(1) and getattr(self.server, "after_socket_eof", None):
                    self.server.after_socket_eof()
            self.close_connection = True
            return
        self.respond({}, 404)

    def do_POST(self):
        assert self.headers["X-Hub-Stream-" + "a" * 48] == "Hub-Web"
        if self.path == "/watch/api/host/stream/webrtc":
            self.rfile.read(int(self.headers["Content-Length"]))
            if getattr(self.server, "inspect_rtc_offer", None):
                self.server.inspect_rtc_offer()
                return self.respond({}, 409)
            if getattr(self.server, "before_rtc_answer", None):
                self.server.before_rtc_answer()
            self.server.rtc_live = True
            return self.respond(b"fixture-sdp", 201, {"Location": self.path + "/42",
                                                    "Content-Type": "application/sdp"})
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.path == "/watch/api/host":
            if getattr(self.server, "fail_add", False):
                return self.respond({}, 503)
            assert body == {"address": "127.0.0.1", "http_port": 47989}
            assert all(address != body["address"] or host_id == getattr(self.server, "rejected_host", None)
                       for host_id, address in self.server.addresses.items())
            host_id = len(self.server.addresses) + 1
            self.server.addresses[host_id] = body["address"]
            self.server.sunshine.gateway_add_count = host_id
            self.server.sunshine.gateway_approved.clear()
            return self.respond({"host": self.detail(host_id)})
        if self.path == "/watch/api/pair":
            assert body == {"host_id": len(self.server.addresses)}
            self.server.sunshine.gateway_request = True
            self.send_response(200)
            self.send_header("Content-Type", "application/x-ndjson")
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(b'{"Pin":')
            self.wfile.flush()
            self.wfile.write(b'"0007"}\n')
            self.wfile.flush()
            assert self.server.sunshine.gateway_approved.wait(8), "Hub did not approve the gateway PIN"
            self.wfile.write(json.dumps({"Paired": self.detail(body["host_id"])}).encode() + b"\n")
            self.close_connection = True
            return
        self.respond({}, 404)

    def do_PATCH(self):
        assert self.path == "/watch/api/host/stream/webrtc/42"
        assert self.headers["Content-Type"] == "application/trickle-ice-sdpfrag"
        self.server.rtc_checked.set()
        if self.server.rtc_live:
            return self.respond(b"", 204)
        self.respond(b"stream not found", 404)

    def do_DELETE(self):
        assert self.path == "/watch/api/host/stream/webrtc/42"
        assert self.headers["X-Hub-Stream-" + "a" * 48] == "Hub-Web"
        if self.server.rtc_live:
            self.server.rtc_stopped.set()
            self.server.rtc_live = False
            return self.respond(b"", 200)
        self.respond(b"stream not found", 404)

class SunshineTLS(ThreadingHTTPServer):
    def __init__(self, address, handler):
        super().__init__(address, handler)
        self.requests = []
        self.initialized = True
        self.clients = []
        self.apps = [{"name": "Desktop", "image-path": "desktop.png", "wait-all": False}]
        self.stream_config = {"max_bitrate": "12345", "hevc_mode": "0", "port": "47989",
                              "global_prep_cmd": '[{"do":"echo test"}]'}

    def handle_error(self, request, peer):
        # Hub can close after inspecting the certificate without sending an HTTP request.
        if not isinstance(sys.exception(), ConnectionResetError):
            super().handle_error(request, peer)

    def get_request(self):
        sock, peer = super().get_request()
        try:
            sock.settimeout(3)
            return self.context.wrap_socket(sock, server_side=True), peer
        except Exception:
            sock.close()
            raise


@contextlib.contextmanager
def background(server):
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    with server:
        thread.start()
        try:
            yield server
        finally:
            server.shutdown()
            thread.join(timeout=5)


def request(port, path, auth=None, *, body=None, method=None, headers=None, tls=False,
            raw_response=False, timeout=5, address="127.0.0.1"):
    headers = {"X-Hub-Request": "1", **(headers or {})}
    if auth is not None:
        headers["Authorization"] = auth
    if body is not None:
        headers["Content-Type"] = "application/json"
    client = (http.client.HTTPSConnection(address, port, timeout=timeout,
                                          context=ssl._create_unverified_context())
              if tls else http.client.HTTPConnection(address, port, timeout=timeout))
    with contextlib.closing(client):
        client.request(method or ("POST" if body is not None else "GET"), path,
                       json.dumps(body) if body is not None else None, headers)
        with client.getresponse() as response:
            raw = response.read()
            if raw_response:
                return response.status, response.headers, raw
            return response.status, json.loads(raw) if response.headers["Content-Type"].startswith("application/json") else raw


def wait_for(check, process=None, wait_seconds=5):
    deadline = time.monotonic() + wait_seconds
    while time.monotonic() < deadline:
        if process is not None and process.poll() is not None:
            raise AssertionError(f"Hub exited with {process.returncode}")
        try:
            result = check()
            if result:
                return result
        except ConnectionRefusedError:
            pass
        time.sleep(0.05)
    raise AssertionError("Timed out waiting for Hub")


@contextlib.contextmanager
def hub(command, env, port, *, tls=False, check_binary=None, address="127.0.0.1"):
    process = subprocess.Popen(command, env=env)
    try:
        wait_for(lambda: request(port, "/healthz", tls=tls, address=address) == (200, {"status": "ok"}), process)
        if check_binary:
            subprocess.run([check_binary, "--healthcheck"], env=env, check=True)
        yield process
    finally:
        if process.poll() is None:
            process.terminate()
        process.wait(timeout=7)


def verify_browser_access(port, credentials, auth, *, tls=False, setup=False):
    origin = f'{"https" if tls else "http"}://127.0.0.1:{port}'
    browser = {"Origin": origin, "Sec-Fetch-Mode": "same-origin"}
    navigation = {"Accept": "text/html", "Sec-Fetch-Mode": "navigate"}

    def send(path, **kwargs):
        return request(port, path, tls=tls, raw_response=True, **kwargs)

    status, headers, _ = send("/", headers=navigation)
    assert status == 303 and headers["Location"] == "/login" and not headers["WWW-Authenticate"]
    player = "/watch/desktop/Game-PC?videoSize=1080p"
    status, headers, _ = send(player, headers=navigation)
    assert status == 303 and parse_qs(urlsplit(headers["Location"]).query)["next"] == [player]
    status, _, login_page = send("/login")
    assert status == 200 and b'rel="icon" type="image/png" href="/hub-logo.png"' in login_page
    status, headers, logo = send("/hub-logo.png")
    assert status == 200 and headers["Content-Type"] == "image/png" and logo == (STATIC / "hub-logo.png").read_bytes()
    assert send("/favicon.ico")[1]["Location"] == "/hub-logo.png"
    assert send("/api/login", body=credentials, headers={"Origin": "https://other.invalid"})[0] == 403
    status, headers, _ = send("/api/login", body={**credentials, "password": "incorrect"}, headers=browser)
    assert status == 401 and not headers["WWW-Authenticate"]
    status, headers, _ = send("/api/login", body=credentials, headers=browser)
    assert status == 200
    cookie, *flags = [part.strip() for part in headers["Set-Cookie"].split(";")]
    assert {"Path=/", "HttpOnly", "SameSite=Lax", "Max-Age=28800"} <= set(flags)
    assert ("Secure" in flags) == tls
    signed_in = {**browser, "Cookie": cookie}
    assert send("/", headers=signed_in)[0] == 200
    protected = "/api/setup" if setup else "/api/hosts"
    assert send(protected, headers=signed_in)[0] == 200
    assert json.loads(send("/api/session", headers=signed_in)[2]) == {"mode": "web"}
    assert send(protected, headers={"Cookie": cookie, "Host": f"localhost:{port}"})[0] == 401
    assert send("/api/logout", body={}, headers={**signed_in, "Sec-Fetch-Site": "cross-site"})[0] == 403
    status, headers, _ = send("/api/logout", body={}, headers=signed_in)
    assert status == 200 and "Max-Age=0" in headers["Set-Cookie"]
    assert send(protected, headers=signed_in)[0] == 401
    status, headers, _ = send(protected)
    assert status == 401 and headers["WWW-Authenticate"].startswith("Basic")
    assert request(port, protected, auth, tls=tls)[0] == 200


def verify(binary, old_command, directory):
    config_path = directory / "hub.json"
    access_path = directory / "hub-access.json"
    settings_path = directory / "pairing-settings.json"
    context, first_pin = certificate(directory, "first")
    next_context, second_pin = certificate(directory, "second")
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    env = {**os.environ, "HUB_CONFIG": str(config_path), "HUB_SETUP": "1",
           "HUB_SETUP_BIND": "127.0.0.1", "HUB_SETUP_PORT": str(port)}
    for name in ("HUB_USERNAME", "HUB_PASSWORD"):
        env.pop(name, None)

    with background(ThreadingHTTPServer(("127.0.0.1", 47989), Fixture)):
        with background(SunshineTLS(("127.0.0.1", 47990), Fixture)) as sunshine:
            sunshine.context = context
            with hub(old_command or [binary], env, port, check_binary=None if old_command else binary):
                if old_command:
                    credentials = json.loads(access_path.read_text())
                    assert request(port, "/")[0] == 401
                else:
                    assert request(port, "/") == (200, (STATIC / "setup.html").read_bytes())
                    assert not access_path.exists()
                    assert request(port, "/api/hosts")[0] == 409
                    remote = {"Host": f"hub.local:{port}", "Origin": f"http://hub.local:{port}"}
                    assert request(port, "/api/account/setup", headers=remote) == (200, {"code_required": False})
                    credentials = {"username": "hub-fixture", "password": "wizard-fixture-only"}
                    setup = {**credentials, "confirm_password": credentials["password"]}
                    assert request(port, "/api/account/setup", body=setup, headers={**remote, "Origin": "https://other.invalid"})[0] == 403
                    status, headers, _ = request(port, "/api/account/setup", body=setup, headers=remote, raw_response=True)
                    assert status == 200 and "HttpOnly" in headers["Set-Cookie"]
                    assert request(port, "/api/account/setup", body=setup, headers=remote)[0] == 401
                    assert "password" not in json.loads(access_path.read_text())
                assert access_path.stat().st_mode & 0o777 == 0o600
                auth = "Basic " + base64.b64encode(f'{credentials["username"]}:{credentials["password"]}'.encode()).decode()
                assert request(port, "/")[0] == 401
                if not old_command:
                    verify_browser_access(port, credentials, auth, setup=True)
                    assert request(port, "/", auth) == (200, (STATIC / "setup.html").read_bytes())
                assert request(port, "/api/hosts", auth)[0] == 409
                assert request(port, "/api/setup", auth)[0] == 200
                options = {"networks": ["127.0.0.1/32"], "scan": True}
                assert request(port, "/api/setup", auth, body=options, headers={"Origin": "https://other.invalid"})[0] == 403
                assert request(port, "/api/setup", auth, body={"networks": ["0.0.0.0/0"]})[0] == 400
                assert request(port, "/api/setup", auth, body=options) == (200, {"status": "ok"})
                wait_for(lambda: request(port, "/api/hosts", auth)[1]["last_scan"])
                status, host = request(port, "/api/hosts", auth, body={"address": "localhost", "alias": "游戏电脑"})
                assert status == 200 and host["name"] == "游戏电脑", (status, host)
                assert {"scan", "manual"} <= set(host["sources"]), host
                login = {"username": "sunshine", "password": "fixture-password"}
                remote = {"Host": f"hub.local:{port}", "Origin": f"http://hub.local:{port}"}
                assert request(port, SETTINGS + "/test", auth, body=login, headers=remote) == (200, {"ok": True, "configured": False})
                assert not settings_path.exists()
                assert request(port, SETTINGS, body=login, headers=remote)[0] == 401
                assert request(port, SETTINGS, auth, body=login, headers=remote) == (200, {"ok": True, "configured": True})
                assert json.loads(settings_path.read_text())[HOST_ID]["certificate_sha256"] == first_pin
                assert settings_path.stat().st_mode & 0o777 == 0o600

            saved_access = access_path.read_bytes()
            saved_settings = settings_path.read_bytes()
            state_path = directory / "saved-hosts.json"
            (directory / "hosts.json").rename(state_path)
            config = json.loads(config_path.read_text())
            config.update({"state_file": state_path.name, "scan": False, "mdns": False,
                           "mappings": {"127.0.0.1/32": "10.1.2.3/32"},
                           "fixture_marker": "keep",
                           "tls": {"cert": "first.pem", "key": "first.key"}})
            config_path.write_text(json.dumps(config))

            with hub([binary], env, port, tls=True, check_binary=binary):
                verify_browser_access(port, credentials, auth, tls=True)
                def get(path, **kwargs):
                    return request(port, path, auth, tls=True, **kwargs)

                for route, name in (("/", "index.html"), ("/app.js", "app.js"),
                                    ("/dropdown.js", "dropdown.js"), ("/style.css", "style.css"),
                                    ("/setup.js", "setup.js")):
                    assert get(route) == (200, (STATIC / name).read_bytes())
                for module in (STATIC / "panel").glob("*.js"):
                    route = "/panel/" + module.name
                    assert request(port, route, tls=True)[0] == 401
                    status, headers, body = get(route, raw_response=True)
                    assert status == 200 and headers["Content-Type"].startswith("text/javascript")
                    assert body == module.read_bytes()
                assert get("/api/setup")[0] == 409
                assert get("/api/hosts", headers={"X-Hub-Request": "0"})[0] == 403

                def online_host():
                    status, body = get("/api/hosts")
                    assert status == 200 and body["mdns"] == "disabled"
                    return next((host for host in body["hosts"] if host["online"]), None)

                restored = get("/api/hosts")[1]["hosts"][0]
                assert restored["id"] == HOST_ID and restored["name"] == "游戏电脑"
                host = wait_for(online_host, wait_seconds=30)
                assert host["id"] == HOST_ID and host["ip"] == "127.0.0.1"
                assert host["name"] == "游戏电脑" and host["connect_address"] == "10.1.2.3"
                assert host["currentgame"] == 123 and host["gamestream_https_port"] == 47984
                assert host["pairing_configured"] is True
                assert get("/api/scan", method="POST")[0] == 202
                assert get(SETTINGS) == (200, {"configured": True, "editable": True, "username": "sunshine"})
                assert get(PAIR_PATH) == (200, {"pairings": [
                    {"id": PAIR_ID, "name": "Moonlight fixture", "address": "10.0.0.2"}]})
                assert get(PAIR_PATH, body={"pairing_id": PAIR_ID, "pin": "0042", "name": " Living room "}) == (200, {"status": True})
                assert access_path.read_bytes() == saved_access and settings_path.read_bytes() == saved_settings

                sunshine.context = next_context
                sent = len(sunshine.requests)
                status, error = get(PAIR_PATH)
                assert status == 409 and error["code"] == "host_identity_changed"
                assert len(sunshine.requests) == sent and settings_path.read_bytes() == saved_settings
                assert get(SETTINGS, body={**login, "rebind": True}) == (200, {"ok": True, "configured": True})
                assert json.loads(settings_path.read_text())[HOST_ID]["certificate_sha256"] == second_pin
                assert get(PAIR_PATH)[0] == 200

            with hub([binary], env, port, tls=True):
                wait_for(lambda: request(port, PAIR_PATH, auth, tls=True)[0] == 200, wait_seconds=30)
                assert access_path.read_bytes() == saved_access
                response, headers, _ = request(port, "/api/login", body=credentials, tls=True, raw_response=True)
                assert response == 200
                session = {"Cookie": headers["Set-Cookie"].split(";", 1)[0]}
                new_password = "replacement-fixture-only"
                change = {"current_password": credentials["password"], "password": new_password, "confirm_password": new_password}
                endpoint = "/api/account/password"
                assert request(port, endpoint, body=change, tls=True)[0] == 401
                assert request(port, endpoint, headers=session, body={**change, "current_password": "wrong"}, tls=True)[0] == 400
                assert request(port, endpoint, headers=session, body={**change, "confirm_password": "mismatch"}, tls=True)[0] == 400
                assert request(port, endpoint, headers={**session, "Origin": "https://other.invalid"}, body=change, tls=True)[0] == 403
                assert request(port, endpoint, headers=session, body=change, tls=True)[0] == 200
                assert request(port, "/api/hosts", headers=session, tls=True)[0] == 401
                assert request(port, "/api/hosts", auth, tls=True)[0] == 401
                auth = "Basic " + base64.b64encode(f'{credentials["username"]}:{new_password}'.encode()).decode()
                assert request(port, "/api/account", auth, tls=True) == (200, {"username": credentials["username"]})
                unchanged = {"username": credentials["username"], "current_password": new_password}
                assert request(port, "/api/account", auth, body=unchanged, tls=True) == (200, {"ok": True, "changed": False})
                rename_account = {**unchanged, "username": "new-hub-fixture", "password": "", "confirm_password": ""}
                assert request(port, "/api/account", auth, body={**rename_account, "username": "invalid:name"}, tls=True)[0] == 400
                assert request(port, "/api/account", auth, body=rename_account, tls=True)[0] == 200
                assert request(port, "/api/hosts", auth, tls=True)[0] == 401
                auth = "Basic " + base64.b64encode(f'{rename_account["username"]}:{new_password}'.encode()).decode()
                assert request(port, "/api/account", auth, tls=True) == (200, {"username": rename_account["username"]})
                rename_host = "/api/hosts/" + HOST_ID + "/rename"
                status, host = request(port, rename_host, auth, body={"alias": "  家里的电脑  "}, tls=True)
                assert status == 200 and host["alias"] == host["name"] == "家里的电脑"
                assert json.loads(state_path.read_text())[HOST_ID]["manual"]["alias"] == "家里的电脑"
                remote_writes = sum(method == "POST" for method, _, _ in sunshine.requests)
                assert request(port, "/api/hosts/" + HOST_ID + "/remove", auth, body={}, tls=True) == (200, {"ok": True})
                assert request(port, "/api/hosts", auth, tls=True)[1]["hosts"] == []
                assert HOST_ID not in json.loads(state_path.read_text())
                assert HOST_ID not in json.loads(settings_path.read_text())
                assert request(port, "/api/scan", auth, body={}, tls=True)[0] == 202
                wait_for(lambda: request(port, "/api/hosts", auth, tls=True)[1]["last_scan"])
                rediscovered = request(port, "/api/hosts", auth, tls=True)[1]["hosts"]
                assert len(rediscovered) == 1 and rediscovered[0]["id"] == HOST_ID
                assert rediscovered[0]["sources"] == ["scan"] and rediscovered[0]["name"] != "游戏电脑"
                assert rediscovered[0]["pairing_configured"] is False
                status, host = request(port, rename_host, auth, body={"alias": "自动发现的电脑"}, tls=True)
                assert status == 200 and host["alias"] == host["name"] == "自动发现的电脑"
                assert json.loads(state_path.read_text())[HOST_ID]["alias"] == "自动发现的电脑"
                status, host = request(port, rename_host, auth, body={"alias": ""}, tls=True)
                assert status == 200 and host["alias"] == "" and host["name"] == host["hostname"]
                assert sum(method == "POST" for method, _, _ in sunshine.requests) == remote_writes
                assert request(port, "/api/hosts/" + HOST_ID + "/remove", auth, body={}, tls=True) == (200, {"ok": True})

            with hub([binary], env, port, tls=True):
                assert request(port, "/api/account", auth, tls=True) == (200, {"username": rename_account["username"]})
                assert request(port, "/api/hosts", auth, tls=True)[1]["hosts"] == []
                status, host = request(port, "/api/hosts", auth, body={"address": "localhost"}, tls=True)
                assert status == 200 and host["id"] == HOST_ID
                discovery = "/api/discovery"
                assert request(port, discovery, tls=True)[0] == 401
                status, current = request(port, discovery, auth, tls=True)
                off = {"mdns": False, "scan": False, "networks": ["127.0.0.1/32"], "mdns_status": "disabled",
                       "auto_networks": False, "configured_networks": ["127.0.0.1/32"],
                       "ipv6_configured": False,
                       "scan_interface": None, "scan_interfaces": current["scan_interfaces"]}
                assert (status, current) == (200, off)
                assert request(port, discovery, auth, body={"mdns": False}, tls=True)[0] == 400
                change = {"mdns": False, "scan": False,
                          "networks": [" 127.0.0.1 ", "127.0.0.3/31", "127.0.0.1/32"]}
                assert request(port, discovery, body=change, tls=True)[0] == 401
                assert request(port, discovery, auth, body=change, headers={"Origin": "https://other.invalid"}, tls=True)[0] == 403
                previous = config_path.read_bytes()
                for invalid in ([], ["not-an-ip"], ["127.0.0.0/19"], ["127.0.0.2/32"]):
                    assert request(port, discovery, auth, body={**change, "networks": invalid}, tls=True)[0] == 400
                    assert config_path.read_bytes() == previous
                off["networks"] = ["127.0.0.1/32", "127.0.0.2/31"]
                off["configured_networks"] = off["networks"]
                assert request(port, discovery, auth, body=change, tls=True) == (200, off)
                assert request(port, discovery, auth, tls=True) == (200, off)
                status, enabled = request(port, discovery, auth, body={"mdns": True, "scan": True}, tls=True)
                assert status == 200 and enabled["mdns"] and enabled["scan"]
                assert enabled["mdns_status"] in ("listening", "unavailable")
                wait_for(lambda: request(port, "/api/hosts", auth, tls=True)[1]["last_scan"])
                assert request(port, discovery, auth, body={"mdns": False, "scan": True}, tls=True) == (200, {**off, "scan": True})
                assert json.loads(config_path.read_text())["fixture_marker"] == "keep"

            with hub([binary], env, port, tls=True):
                assert request(port, discovery, auth, tls=True) == (200, {**off, "scan": True})
                status, automatic = request(port, discovery, auth, body={"mdns": False, "scan": False,
                                            "auto_networks": True}, tls=True)
                assert status == 200 and automatic["auto_networks"]
                assert automatic["configured_networks"] == off["configured_networks"]
                assert set(automatic["configured_networks"]) <= set(automatic["networks"])
                assert json.loads(config_path.read_text())["networks"] == off["configured_networks"]
                preferences = {"mdns": False, "scan": False, "scan_interface": "fixture-unplugged"}
                assert request(port, discovery, auth, body={**preferences, "scan_interface": []}, tls=True)[0] == 400
                status, selected = request(port, discovery, auth, body=preferences, tls=True)
                assert status == 200 and selected["scan_interface"] == "fixture-unplugged"
                assert selected["networks"] == off["configured_networks"]

            with hub([binary], env, port, tls=True):
                status, automatic = request(port, discovery, auth, tls=True)
                assert status == 200 and automatic["auto_networks"] and not automatic["scan"]
                assert automatic["configured_networks"] == off["configured_networks"]
                assert automatic["scan_interface"] == "fixture-unplugged"
                status, automatic = request(port, discovery, auth, body={**preferences, "scan_interface": None}, tls=True)
                assert status == 200 and automatic["scan_interface"] is None
    print("Hub compatibility checks passed.")


def verify_sunshine_setup(binary, directory):
    directory.mkdir()
    tls, fingerprint = certificate(directory, "setup")
    config = directory / "hub.json"
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    env = {**os.environ, "HUB_CONFIG": str(config), "HUB_PASSWORD": "test-hub-password",
           "HUB_USERNAME": "hub"}
    auth = "Basic " + base64.b64encode(b"hub:test-hub-password").decode()
    with background(ThreadingHTTPServer(("127.0.0.1", 47989), Fixture)) as discovery:
        with (background(SunshineTLS(("127.0.0.1", 47990), Fixture)) as sunshine,
              background(ThreadingHTTPServer(("127.0.0.1", 0), GatewayFixture)) as gateway):
            gateway.addresses, gateway.sunshine = {}, sunshine
            gateway.ready = False
            gateway.rtc_checked = threading.Event()
            gateway.rtc_stopped = threading.Event()
            sunshine.gateway_approved = threading.Event()
            config.write_text(json.dumps({"bind": "127.0.0.1", "port": port,
                                          "networks": ["127.0.0.1/32"], "scan": False, "mdns": False,
                                          "web_stream": {"port": gateway.server_port,
                                                         "auth_header": "X-Hub-Stream-" + "a" * 48}}))
            sunshine.context, sunshine.initialized = tls, False
            with hub([binary], env, port):
                assert request(port, "/api/hosts", auth)[1]["gateway_status"] in ("starting", "unavailable")
                gateway.ready = True
                wait_for(lambda: request(port, "/api/hosts", auth)[1]["gateway_status"] == "ready")
                remote = {"Host": f"hub.local:{port}", "Origin": f"http://hub.local:{port}"}
                assert request(port, "/api/hosts", auth, body={"address": "127.0.0.1"})[0] == 200
                status, settings = request(port, SETTINGS, auth, headers=remote)
                assert status == 200 and settings["initial_setup"] == fingerprint
                wait_for(lambda: request(port, "/api/hosts", auth)[1]["hosts"][0].get("setup_status") == "required")
                path = SETTINGS + "/initialize"
                login = {"username": "sunshine", "password": "fixture-password",
                         "confirm_password": "fixture-password", "initial_setup": fingerprint}
                assert request(port, path, body=login)[0] == 401
                assert request(port, path, auth, body=login, headers={**remote, "Origin": "http://other.invalid"})[0] == 403
                assert request(port, path, auth, body={**login, "confirm_password": "wrong"})[0] == 400
                status, error = request(port, path, auth, body={**login, "initial_setup": "0" * 64})
                assert status == 409 and error["code"] == "host_identity_changed"
                assert not any(method == "POST" for method, _, _ in sunshine.requests)
                assert request(port, path, auth, body=login, headers=remote) == (200, {"ok": True, "configured": True})
                assert sunshine.initialized
                saved = directory / "pairing-settings.json"
                assert json.loads(saved.read_text())[HOST_ID]["certificate_sha256"] == fingerprint
                assert request(port, SETTINGS, auth) == (
                    200, {"configured": True, "editable": True, "username": "sunshine"})
                assert request(port, PAIR_PATH, auth)[0] == 200
                assert request(port, path, auth, body=login)[0] == 409
                assert [row for row in sunshine.requests if row[0] == "POST"] == [
                    ("POST", "/api/password", None)]
                assert request(port, WEB_PAIR, body={})[0] == 401
                assert request(port, WEB_PAIR, auth, body={}, headers={**remote, "Origin": "http://other.invalid"})[0] == 403
                status, error = request(port, WEB_APPS, auth)
                assert status == 409 and error["code"] == "gateway_pairing_required"
                unpaired_launch = f"/watch/desktop/{HOST_ID}"
                status, error = request(port, unpaired_launch, auth)
                assert status == 404 and error["code"] == "gateway_pairing_required"
                status, _, page = request(port, unpaired_launch, auth,
                                          headers={"Accept": "text/html"}, raw_response=True)
                assert status == 404 and b'id="player-repair" type="button" >' in page
                host = request(port, "/api/hosts", auth)[1]["hosts"][0]
                assert host["web_stream_configured"] and not host.get("web_stream")
                sunshine.client_list_failures = 1
                assert request(port, WEB_PAIR, auth, body={}, headers=remote) == (200, {"ok": True})
                assert request(port, WEB_APPS, auth) == (200, {"apps": [
                    {"title": "Desktop", "app_id": 123}, {"title": "Fixture Game", "app_id": 456}]})
                mappings = directory / "web-stream-hosts.json"
                assert json.loads(mappings.read_text()) == {
                    HOST_ID: {"gateway_id": 1, "client_name": sunshine.clients[0]["name"]}}
                assert request(port, "/api/hosts", auth)[1]["hosts"][0]["web_stream_pairing_unverified"]
                assert request(port, WEB_PAIR, auth, body={}) == (200, {"ok": True})
                assert json.loads(mappings.read_text()) == {
                    HOST_ID: {"gateway_id": 1, "client_id": GATEWAY_CLIENT_ID}}
                assert len(sunshine.clients) == 1
                host = request(port, "/api/hosts", auth)[1]["hosts"][0]
                assert host["web_stream"] and not host.get("web_stream_pairing_unverified")
                missing_app = f"/watch/desktop/{HOST_ID}?app=999999"
                assert request(port, missing_app, auth)[1]["code"] == "stream_app_not_found"
                status, _, page = request(port, missing_app, auth,
                                          headers={"Accept": "text/html"}, raw_response=True)
                assert status == 409 and b"__HUB_" not in page
                assert f'href="/?choose-app={HOST_ID}" >'.encode() in page
                assert b'id="player-retry" type="button" hidden' in page
                assert request(port, "/components.css", auth, raw_response=True)[1]["Content-Type"].startswith("text/css")
                launch = f"/watch/desktop/{HOST_ID}?app=456&fps=120&bitrate=25000&hdr=true&transport=websocket"
                status, headers, _ = request(port, launch, auth, raw_response=True)
                params = parse_qs(urlsplit(headers["Location"]).query)
                assert status == 303 and params["appId"] == ["456"] and re.fullmatch(r"[0-9a-f]{32}", params["hubLaunch"][0])
                assert (params["fps"], params["bitrate"], params["hdr"], params["dataTransport"]) == (
                    ["120"], ["25000"], ["true"], ["websocket"])
                verify_automatic_mouse(port, auth, sunshine, discovery, gateway, directory)
                verify_management(port, auth, sunshine, discovery)
                verify_page_close(port, auth, sunshine, discovery, gateway)
                verify_gateway_address_change(port, auth, gateway, mappings)
                verify_gateway_pairing_rejected(port, auth, gateway, mappings)
                preferences = {"scan": False, "mdns": False, "networks": ["127.0.0.2"]}
                assert request(port, "/api/discovery", auth, body=preferences)[0] == 200
                hosts = request(port, "/api/hosts", auth)[1]["hosts"]
                assert len(hosts) == 1 and hosts[0]["id"] == HOST_ID and not hosts[0]["online"]
                assert HOST_ID in json.loads((directory / "hosts.json").read_text())
                assert request(port, "/api/discovery", auth, body={**preferences, "networks": ["127.0.0.1"]})[0] == 200
                assert request(port, "/api/hosts", auth)[1]["hosts"][0]["id"] == HOST_ID
                status, detected = request(port, "/api/discovery", auth,
                                           body={**preferences, "auto_networks": True, "networks": []})
                assert status == 200 and detected["auto_networks"] and detected["configured_networks"] == []
                assert "127.0.0.1/32" not in detected["networks"]
                assert request(port, "/api/hosts", auth)[1]["hosts"][0]["id"] == HOST_ID

                # Keep an old tab across a Hub restart. The in-flight gateway
                # stream ID is process-local, so cleanup must use the log proof.
                assert request(port, "/api/discovery", auth, body={
                    **preferences, "auto_networks": False, "networks": ["127.0.0.1"],
                })[0] == 200
                assert request(port, "/api/hosts", auth, body={"address": "127.0.0.1"})[0] == 200
                discovery.stream_state = b"SUNSHINE_SERVER_BUSY"
                discovery.current_game = 456
                sunshine.clients[:] = [{"enabled": True, "uuid": REPLACEMENT_CLIENT_ID}]
                sunshine.stream_log = b"[2026-01-01 13:00:00.000]: Info: Sunshine version: fixture\n"
                status, headers, response = request(port, f"/watch/desktop/{HOST_ID}?app=456", auth, raw_response=True)
                assert status == 303, (status, response)
                status, page_html = request(port, headers["Location"], auth)
                assert status == 200
                page = re.search(rb'data-stream-page="([0-9a-f]{32})"', page_html)[1].decode()
                assert request(port, "/api/stream-pages/touch", auth, body={"page": page, "connected": True})[0] == 200
                sunshine.stream_log += (
                    b"[2026-01-01 13:00:01.000]: Info: New streaming session started [active sessions: 1]\n"
                    b"[2026-01-01 13:00:02.000]: Info: CLIENT CONNECTED\n"
                )
                ends_before_restart = sum(path == "/api/apps/close" for _, path, _ in sunshine.requests)
            with hub([binary], env, port):
                assert request(port, "/api/hosts", auth)[1]["hosts"][0]["web_stream"]
                assert discovery.stream_state == b"SUNSHINE_SERVER_BUSY"
                sunshine.stream_log += b"[2026-01-01 13:00:03.000]: Info: CLIENT DISCONNECTED\n"
                assert request(port, "/api/stream-pages/leave", auth, body={"page": page, "connected": True})[0] == 200
                wait_for(lambda: sum(path == "/api/apps/close" for _, path, _ in sunshine.requests) == ends_before_restart + 1,
                         wait_seconds=9)
                wait_for(lambda: request(port, "/api/hosts", auth)[1]["hosts"][0]["state"] == "free", wait_seconds=9)
            verify_legacy_cursor_migration(binary, env, port, auth, sunshine, discovery, directory)
    print("Sunshine first-run setup and management checks passed.")


def verify_management(port, auth, sunshine, discovery):
    base = f"/api/hosts/{HOST_ID}/manage/"
    apps = base + "apps"
    config = base + "streaming"
    restart = base + "restart"
    force_restart = restart + "/force"
    end_session = base + "session/end"
    prior_closes = sum(path == "/api/apps/close" for _, path, _ in sunshine.requests)
    remote = {"Host": f"hub.local:{port}", "Origin": f"http://hub.local:{port}"}
    assert request(port, apps, headers=remote)[0] == 401
    status, result = request(port, apps, auth, headers=remote)
    assert status == 200 and result["apps"] == [{"index": 0, "name": "Desktop", "command": ""}]
    change = {"action": "save", "revision": result["revision"], "index": 0, "name": "My Desktop", "command": ""}
    assert request(port, apps, auth, body=change, headers=remote) == (200, {"ok": True})
    assert sunshine.apps[0]["image-path"] == "desktop.png" and sunshine.apps[0]["wait-all"] is False
    assert request(port, apps, auth, body=change)[0] == 409
    result = request(port, apps, auth)[1]
    assert request(port, apps, auth, body={"action": "save", "revision": result["revision"],
                                          "name": "Test app", "command": "example.exe"})[0] == 200
    result = request(port, apps, auth)[1]
    assert [row["name"] for row in result["apps"]] == ["My Desktop", "Test app"]
    assert request(port, apps, auth, body={"action": "delete", "revision": result["revision"], "index": 1})[0] == 200
    assert len(sunshine.apps) == 1
    status, result = request(port, config, auth)
    assert status == 200 and result["settings"]["max_bitrate"] == "12345"
    assert "global_prep_cmd" not in result["settings"]
    change = {"revision": result["revision"], "settings": {"max_bitrate": 50000, "hevc_mode": 2}}
    assert request(port, config, auth, body={**change, "settings": {"port": 48000}})[0] == 400
    assert request(port, config, auth, body=change) == (200, {"ok": True})
    assert sunshine.stream_config == {"max_bitrate": "50000", "hevc_mode": "2", "port": "47989",
                                      "global_prep_cmd": '[{"do":"echo test"}]'}
    assert request(port, config, auth, body=change)[0] == 409
    discovery.stream_state = b"SUNSHINE_SERVER_BUSY"
    status, response = request(port, restart, auth, body={})
    assert status == 409 and response["code"] == "sunshine_not_idle"
    assert not any(path == "/api/restart" for _, path, _ in sunshine.requests)
    assert request(port, force_restart, body={})[0] == 401
    assert request(port, force_restart, auth, body={}, headers={"Origin": "https://other.invalid"})[0] == 403
    sunshine.stream_log = b"[2026-01-01 13:00:00.000]: Info: Sunshine version: fixture\n"
    assert request(port, force_restart, auth, body={}) == (200, {"ok": True})
    assert sum(path == "/api/restart" for _, path, _ in sunshine.requests) == 1
    def restart_status():
        hosts = request(port, "/api/hosts", auth)[1]["hosts"]
        return next(host for host in hosts if host["id"] == HOST_ID).get("restart_status")
    assert restart_status() == "waiting"
    assert request(port, force_restart, auth, body={})[0] == 409
    wait_for(lambda: restart_status() in ("recovered", "reachable"), wait_seconds=32)
    assert restart_status() == "reachable"
    sunshine.on_close_app = lambda: setattr(discovery, "stream_state", b"SUNSHINE_SERVER_FREE")
    assert request(port, end_session, auth)[0] == 404
    assert request(port, end_session, auth, body={}) == (200, {"ok": True})
    assert sum(path == "/api/apps/close" for _, path, _ in sunshine.requests) == prior_closes + 1
    hosts = request(port, "/api/hosts", auth)[1]["hosts"]
    assert next(host for host in hosts if host["id"] == HOST_ID)["state"] == "free"

    confirmed_end = end_session + "?confirm=1"
    discovery.stream_state = b"SUNSHINE_SERVER_BUSY"
    close_received = threading.Event()
    sunshine.on_close_app = close_received.set
    with ThreadPoolExecutor(max_workers=1) as worker:
        pending = worker.submit(request, port, confirmed_end, auth, body={}, timeout=20)
        assert close_received.wait(3)
        assert not pending.done()
        assert request(port, confirmed_end, auth, body={})[0] == 409
        discovery.stream_state = b"SUNSHINE_SERVER_FREE"
        assert pending.result() == (200, {"ok": True, "state": "free"})
    assert sum(path == "/api/apps/close" for _, path, _ in sunshine.requests) == prior_closes + 2
    assert request(port, confirmed_end, auth, body={}) == (200, {"ok": True, "state": "free"})
    assert sum(path == "/api/apps/close" for _, path, _ in sunshine.requests) == prior_closes + 2

    discovery.stream_state = b"SUNSHINE_SERVER_BUSY"
    assert request(port, confirmed_end, auth, body={}, timeout=20) == (200, {"ok": True, "state": "busy"})
    discovery.stream_state = b"SUNSHINE_SERVER_FREE"
    sunshine.on_close_app = lambda: setattr(discovery, "stream_state", b"SUNSHINE_SERVER_FREE")
    sunshine.drop_restart_response = True
    status, response = request(port, restart, auth, body={})
    assert status == 502 and response["code"] == "sunshine_restart_unconfirmed"
    assert restart_status() == "waiting"
    # A fast restart may be visible only in the log, even if the HTTP response was lost.
    sunshine.stream_log += b"[2026-01-01 13:00:45.000]: Info: Sunshine version: fixture\n"
    wait_for(lambda: restart_status() == "recovered", wait_seconds=8)


def verify_page_close(port, auth, sunshine, discovery, gateway):
    authority = f"hub.local:{port}"
    remote = {"Host": authority}
    http_origin = {**remote, "Origin": f"http://{authority}"}
    login = {"username": "hub", "password": "test-hub-password"}
    status, headers, _ = request(port, "/api/login", body=login, headers=http_origin, raw_response=True)
    assert status == 200
    session = {**http_origin, "Cookie": headers["Set-Cookie"].split(";", 1)[0]}
    socket_path = "/watch/api/host/stream/web_socket"
    upgrade = {"Connection": "Upgrade", "Upgrade": "websocket", "Sec-WebSocket-Version": "13",
               "Sec-WebSocket-Key": "dGhlIHNhbXBsZSBub25jZQ=="}
    assert request(port, socket_path, headers={**http_origin, **upgrade})[0] == 401
    assert request(port, socket_path, headers={**session, **upgrade, "Origin": "http://other.invalid"})[0] == 403
    assert request(port, socket_path, headers={**session, **upgrade}, raw_response=True)[0] == 101

    def launch(app=None, transport=None):
        options = {key: value for key, value in {"app": app, "transport": transport}.items() if value is not None}
        path = f"/watch/desktop/{HOST_ID}?{urlencode(options)}"
        status, headers, _ = request(port, path, headers=session, raw_response=True)
        assert status == 303
        return headers["Location"]

    def open_page(location):
        status, page = request(port, location, headers=session)
        assert status == 200
        assert b'rel="icon" type="image/png" href="/hub-logo.png"' in page
        return re.search(rb'data-stream-page="([0-9a-f]{32})"', page)[1].decode()

    def leave(page, connected=True, headers=None):
        assert request(port, "/api/stream-pages/leave", body={"page": page, "connected": connected},
                       headers={**session, **(headers or {})}) == (200, {"ok": True})

    def ends_issued():
        return sum(path == "/api/apps/close" for _, path, _ in sunshine.requests)

    def host_record():
        return next(host for host in request(port, "/api/hosts", auth)[1]["hosts"] if host["id"] == HOST_ID)

    def close_websocket(app, connected, completed_log, checkpoint_fails_once=False):
        sunshine.stream_log = b"[2026-01-01 11:58:00.000]: Info: Sunshine version: fixture\n"
        discovery.stream_state = b"SUNSHINE_SERVER_BUSY"
        discovery.current_game = app
        page = open_page(launch(app, "websocket"))
        if checkpoint_fails_once:
            sunshine.stream_log_failures = 1
        gateway.hold_socket = True
        try:
            with contextlib.closing(http.client.HTTPConnection("127.0.0.1", port, timeout=5)) as ws:
                ws.request("GET", f"{socket_path}?hubPage={page}", headers={**session, **upgrade})
                with ws.getresponse() as response:
                    assert response.status == 101
                    if checkpoint_fails_once:
                        assert sunshine.stream_log_failures == 0
                    leave(page, connected=connected)
                    ws.sock.shutdown(socket.SHUT_RDWR)
            if completed_log:
                sunshine.stream_log += (
                    b"[2026-01-01 11:58:01.000]: Info: New streaming session started [active sessions: 1]\n"
                    b"[2026-01-01 11:58:02.000]: Info: CLIENT CONNECTED\n"
                    b"[2026-01-01 11:58:03.000]: Info: CLIENT DISCONNECTED\n"
                )
        finally:
            gateway.hold_socket = False

    initial = ends_issued()
    gateway_saw_socket_eof = threading.Event()
    release_gateway_socket = threading.Event()

    def hold_gateway_socket():
        gateway_saw_socket_eof.set()
        release_gateway_socket.wait(12)

    gateway.after_socket_eof = hold_gateway_socket
    try:
        close_websocket(app=123, connected=True, completed_log=False)
        assert gateway_saw_socket_eof.wait(3)
        wait_for(lambda: host_record()["state"] == "free" and ends_issued() == initial + 1, wait_seconds=9)
    finally:
        release_gateway_socket.set()
        gateway.after_socket_eof = None
    close_websocket(app=456, connected=False, completed_log=True, checkpoint_fails_once=True)
    wait_for(lambda: host_record()["state"] == "free" and ends_issued() == initial + 2, wait_seconds=9)
    close_websocket(app=456, connected=False, completed_log=False)
    wait_for(lambda: host_record().get("stream_cleanup_reason") == "activity_unconfirmed", wait_seconds=9)
    assert ends_issued() == initial + 2 and host_record()["state"] == "busy"
    discovery.current_game = 123
    discovery.stream_state = b"SUNSHINE_SERVER_BUSY"
    initial = ends_issued()
    leave(open_page("/watch/stream.html?hostId=1&appId=123"))
    leave(open_page(launch()), connected=False)

    location = launch()
    first, second = open_page(location), open_page(launch())
    leave(first)
    assert "stream_cleanup" not in host_record()
    leave(second)
    assert host_record()["stream_cleanup"] == "waiting"
    refreshed = open_page(location)
    assert "stream_cleanup" not in host_record()
    time.sleep(5.3)
    assert ends_issued() == initial and discovery.stream_state == b"SUNSHINE_SERVER_BUSY"
    beacon = {**remote, "X-Hub-Request": "", "Origin": f"http://{authority}"}
    assert request(port, "/api/stream-pages/leave", body={"page": refreshed, "connected": True},
                   headers={**session, **beacon, "Sec-Fetch-Site": "cross-site"})[0] == 403
    assert request(port, "/api/stream-pages/leave", body={"page": refreshed, "connected": True},
                   headers=beacon)[0] == 401
    close_app = sunshine.on_close_app
    delayed_close = None

    def finish_after_response():
        nonlocal delayed_close
        delayed_close = threading.Timer(2, close_app)
        delayed_close.start()

    sunshine.on_close_app = finish_after_response
    leave(refreshed, headers=beacon)
    leave(refreshed)
    assert host_record()["stream_cleanup"] == "waiting"
    wait_for(lambda: host_record().get("stream_cleanup") == "requested", wait_seconds=8)
    assert ends_issued() == initial + 1 and discovery.stream_state == b"SUNSHINE_SERVER_BUSY"
    wait_for(lambda: host_record()["state"] == "free" and "stream_cleanup" not in host_record())
    delayed_close.join()
    sunshine.on_close_app = close_app

    discovery.stream_state = b"SUNSHINE_SERVER_BUSY"
    discovery.current_game = 456
    game = open_page(launch(app=456))
    assert request(port, "/api/stream-pages/touch", body={"page": game, "connected": True},
                   headers=session) == (200, {"ok": True})
    leave(game, connected=False)
    wait_for(lambda: ends_issued() == initial + 2, wait_seconds=8)
    assert discovery.stream_state == b"SUNSHINE_SERVER_FREE"
    wait_for(lambda: host_record()["state"] == "free" and "stream_cleanup" not in host_record())

    discovery.stream_state = b"SUNSHINE_SERVER_BUSY"
    sunshine.stream_log = b"[2026-01-01 11:59:00.000]: Info: Sunshine version: fixture\n"
    socket_page, rtc_page = open_page(launch(app=456)), open_page(launch(app=456))
    capture_path = f"/watch/capture?hubPage={socket_page}"
    assert request(port, capture_path, headers=http_origin)[0] == 401
    assert request(port, capture_path, headers=session) == (200, None)
    assert request(port, "/watch/hub-player-frame.js", headers=session)[0] == 200
    rtc_offer_received = threading.Event()
    release_rtc_answer = threading.Event()

    def delay_rtc_answer():
        rtc_offer_received.set()
        assert release_rtc_answer.wait(5)

    gateway.before_rtc_answer = delay_rtc_answer
    gateway.hold_socket = True
    try:
        with contextlib.closing(http.client.HTTPConnection("127.0.0.1", port, timeout=5)) as conn:
            conn.request("GET", f"{socket_path}?hubPage={socket_page}", headers={**session, **upgrade})
            with conn.getresponse() as response:
                assert response.status == 101
                sunshine.stream_log += (
                    b"[2026-01-01 11:59:01.000]: Info: New streaming session started [active sessions: 1]\n"
                    b"[2026-01-01 11:59:02.000]: Info: Desktop resolution [2560x1600]\n"
                )
                assert request(port, capture_path, headers=session) == (
                    200, {"width": 2560, "height": 1600, "observed_at": "2026-01-01 11:59:02"}
                )
                rtc_path = f"/watch/api/host/stream/webrtc?hubPage={rtc_page}"
                with contextlib.closing(http.client.HTTPConnection("127.0.0.1", port, timeout=5)) as rtc:
                    rtc.request("POST", rtc_path, body="fixture-sdp",
                                headers={**session, "Content-Type": "application/sdp"})
                    assert rtc_offer_received.wait(3)
                    leave(rtc_page, connected=False)
                release_rtc_answer.set()
                leave(socket_page, connected=False)
                assert gateway.rtc_stopped.wait(3)
                assert not gateway.rtc_checked.is_set()
                time.sleep(5.4)
                assert ends_issued() == initial + 2 and "stream_cleanup" not in host_record()
                conn.sock.shutdown(socket.SHUT_RDWR)
        assert ends_issued() == initial + 2 and discovery.stream_state == b"SUNSHINE_SERVER_BUSY"
    finally:
        release_rtc_answer.set()
        gateway.before_rtc_answer = None
        gateway.hold_socket = False
        gateway.rtc_live = False
    wait_for(lambda: ends_issued() == initial + 3, wait_seconds=13)
    wait_for(lambda: host_record()["state"] == "free" and "stream_cleanup" not in host_record())

    discovery.stream_state = b"SUNSHINE_SERVER_BUSY"
    sunshine.clients.append({"enabled": True})
    sunshine.stream_log = b"[2026-01-01 12:00:00.000]: Info: Sunshine version: fixture\n"
    shared = open_page(launch(app=456))
    sunshine.stream_log += (
        b"[2026-01-01 12:00:01.000]: Info: New streaming session started [active sessions: 1]\n"
        b"[2026-01-01 12:00:02.000]: Info: CLIENT CONNECTED\n"
        b"[2026-01-01 12:00:03.000]: Info: CLIENT DISCONNECTED\n"
        b"[2026-01-01 12:00:04.000]: Info: New streaming session started [active sessions: 1]\n"
        b"[2026-01-01 12:00:05.000]: Info: CLIENT CONNECTED\n"
    )
    leave(shared)
    wait_for(lambda: host_record().get("stream_cleanup") == "retained", wait_seconds=8)
    assert host_record()["stream_cleanup_reason"] == "clients_active"
    assert ends_issued() == initial + 3 and discovery.stream_state == b"SUNSHINE_SERVER_BUSY"

    sunshine.stream_log += b"[2026-01-01 12:00:06.000]: Info: CLIENT DISCONNECTED\n"
    shared = open_page(launch(app=456))
    sunshine.stream_log += (
        b"[2026-01-01 12:00:07.000]: Info: New streaming session started [active sessions: 1]\n"
        b"[2026-01-01 12:00:08.000]: Info: CLIENT CONNECTED\n"
        b"[2026-01-01 12:00:09.000]: Info: New streaming session started [active sessions: 2]\n"
        b"[2026-01-01 12:00:10.000]: Info: CLIENT CONNECTED\n"
        b"[2026-01-01 12:00:11.000]: Info: CLIENT DISCONNECTED\n"
        b"[2026-01-01 12:00:12.000]: Info: CLIENT DISCONNECTED\n"
    )
    sunshine.stream_log_failures = 1
    leave(shared)
    wait_for(lambda: host_record().get("stream_cleanup") == "retrying", wait_seconds=8)
    assert ends_issued() == initial + 3
    wait_for(lambda: ends_issued() == initial + 4, wait_seconds=8)
    wait_for(lambda: host_record()["state"] == "free" and "stream_cleanup" not in host_record())

    # A failed WebRTC offer can leave an app running even before RTSP starts.
    initial = ends_issued()
    sunshine.clients[:] = [sunshine.clients[0]]
    sunshine.stream_log = b"[2026-01-01 12:01:00.000]: Info: Sunshine version: fixture\n"
    page = open_page(launch(app=456, transport="webrtc"))

    def fail_after_launch():
        assert discovery.stream_state == b"SUNSHINE_SERVER_FREE"
        discovery.stream_state = b"SUNSHINE_SERVER_BUSY"
        sunshine.stream_log += b"[2026-01-01 12:01:01.000]: Info: Executing: [fixture.exe] in [Game]\n"

    gateway.inspect_rtc_offer = fail_after_launch
    try:
        rtc = f"/watch/api/host/stream/webrtc?hubPage={page}"
        assert request(port, rtc, body={"sdp": "fixture"}, headers=session, raw_response=True)[0] == 409
    finally:
        del gateway.inspect_rtc_offer
    leave(page, connected=False)
    wait_for(lambda: ends_issued() == initial + 1, wait_seconds=9)
    wait_for(lambda: host_record()["state"] == "free" and "stream_cleanup" not in host_record())

    # A rejected close is retried while its log baseline still matches.
    initial = ends_issued()
    discovery.stream_state = b"SUNSHINE_SERVER_BUSY"
    sunshine.close_failures = 1
    leave(open_page(launch(app=456)))
    wait_for(lambda: host_record().get("stream_cleanup") == "retrying", wait_seconds=9)
    assert ends_issued() == initial + 1 and discovery.stream_state == b"SUNSHINE_SERVER_BUSY"
    wait_for(lambda: ends_issued() == initial + 2, wait_seconds=7)
    wait_for(lambda: host_record()["state"] == "free" and "stream_cleanup" not in host_record())

    # A new session after an ambiguous close must be preserved.
    initial = ends_issued()
    discovery.stream_state = b"SUNSHINE_SERVER_BUSY"
    sunshine.close_failures = 1
    leave(open_page(launch(app=456)))
    wait_for(lambda: host_record().get("stream_cleanup") == "retrying", wait_seconds=9)
    sunshine.stream_log += (
        b"[2026-01-01 12:01:02.000]: Info: New streaming session started [active sessions: 1]\n"
        b"[2026-01-01 12:01:03.000]: Info: CLIENT CONNECTED\n"
    )
    wait_for(lambda: host_record().get("stream_cleanup_reason") == "activity_unconfirmed", wait_seconds=7)
    assert ends_issued() == initial + 1 and discovery.stream_state == b"SUNSHINE_SERVER_BUSY"

    # A different certificate can have the same display name as the gateway.
    discovery.stream_state = b"SUNSHINE_SERVER_BUSY"
    sunshine.clients[:] = [{**sunshine.clients[0], "uuid": "85d86d0c-7e4e-4d6c-9624-dacdfb05a039"}]
    leave(open_page(launch(app=456)))
    wait_for(lambda: host_record().get("stream_cleanup_reason") == "client_unverified", wait_seconds=8)
    assert ends_issued() == initial + 1 and discovery.stream_state == b"SUNSHINE_SERVER_BUSY"


def verify_gateway_address_change(port, auth, gateway, mappings):
    gateway.addresses[1] = "127.0.0.8"
    launch = f"/watch/desktop/{HOST_ID}?app=456"
    assert request(port, WEB_APPS, auth)[1]["code"] == "gateway_address_changed"
    assert request(port, launch, auth)[1]["code"] == "gateway_address_changed"
    status, headers, page = request(port, launch, auth, headers={"Accept": "text/html"}, raw_response=True)
    assert status == 409 and headers["Content-Type"].startswith("text/html")
    assert '修复网页串流配对'.encode() in page and b"__HUB_" not in page
    assert request(port, "/watch/hub-player-error.js", auth)[0] == 200
    before_repair = mappings.read_bytes()
    gateway.fail_add = True
    try:
        assert request(port, WEB_PAIR, auth, body={})[0] == 502
        assert mappings.read_bytes() == before_repair
    finally:
        gateway.fail_add = False
    assert request(port, WEB_PAIR, auth, body={}) == (200, {"ok": True})
    assert gateway.addresses == {1: "127.0.0.8", 2: "127.0.0.1"}
    assert json.loads(mappings.read_text())[HOST_ID] == {"gateway_id": 2, "client_id": REPAIRED_CLIENT_ID}
    status, headers, _ = request(port, launch, auth, raw_response=True)
    assert status == 303 and parse_qs(urlsplit(headers["Location"]).query)["hostId"] == ["2"]


def verify_gateway_pairing_rejected(port, auth, gateway, mappings):
    launch = f"/watch/desktop/{HOST_ID}?app=456"
    address = gateway.addresses.pop(2)
    try:
        assert request(port, WEB_APPS, auth)[1]["code"] == "gateway_host_unavailable"
    finally:
        gateway.addresses[2] = address

    gateway.reject_apps = True
    try:
        status, error = request(port, WEB_APPS, auth)
        assert status == 409 and error["code"] == "gateway_pairing_required"
    finally:
        gateway.reject_apps = False

    gateway.rejected_host = 2
    assert request(port, WEB_APPS, auth)[1]["code"] == "gateway_pairing_required"
    status, _, page = request(port, launch, auth, headers={"Accept": "text/html"}, raw_response=True)
    assert status == 409 and '修复网页串流配对'.encode() in page
    assert request(port, WEB_PAIR, auth, body={}) == (200, {"ok": True})
    assert json.loads(mappings.read_text())[HOST_ID] == {"gateway_id": 3, "client_id": REPLACEMENT_CLIENT_ID}
    status, headers, _ = request(port, launch, auth, raw_response=True)
    assert status == 303 and parse_qs(urlsplit(headers["Location"]).query)["hostId"] == ["3"]


def verify_automatic_mouse(port, auth, sunshine, discovery, gateway, directory):
    endpoint = f"/api/hosts/{HOST_ID}/automatic-mouse"
    player = "/watch/cursor-state?hostId=1"
    previous_log = getattr(sunshine, "stream_log", None)
    previous_game = getattr(discovery, "current_game", None)
    assert request(port, endpoint, body={"enabled": True})[0] == 401
    previous = sunshine.apps[0].copy()
    game = {"name": "Fixture Game", "cmd": "fixture.exe", "detached": ["old.exe"],
            "prep-cmd": [{"do": "prepare", "undo": "restore", "elevated": False}]}
    # Saving either entry sorts the list, so the fixture begins out of order.
    sunshine.apps.insert(0, game.copy())
    assert request(port, endpoint, auth, body={"enabled": True}) == (
        200, {"enabled": True, "mode": None, "windowless": False, "setup_failed": False})
    saved = directory / "automatic-mouse.json"
    assert saved.stat().st_mode & 0o777 == 0o600
    settings = json.loads(saved.read_text())[HOST_ID]
    commands = sunshine.apps[0]
    assert commands["image-path"] == previous["image-path"]
    bootstrap = commands["prep-cmd"][0]
    assert bootstrap["elevated"] is False
    assert bootstrap["do"].startswith("powershell.exe ")
    assert bootstrap["undo"].endswith('cursor-v2.exe" stop')
    assert not commands.get("detached")
    assert request(port, endpoint, auth, body={"enabled": True})[0] == 200
    assert sunshine.apps[0]["prep-cmd"] == [bootstrap]
    assert sunshine.apps[1]["detached"] == game["detached"]
    assert sunshine.apps[1]["prep-cmd"] == game["prep-cmd"] + [bootstrap]

    # Simulate a host configured by an older Hub, where only Desktop has the worker.
    sunshine.apps[1] = game.copy()
    launch = f"/watch/desktop/{HOST_ID}?app=456"
    discovery.stream_state = b"SUNSHINE_SERVER_BUSY"
    assert request(port, launch, auth, raw_response=True)[0] == 303
    assert sunshine.apps[1] == game
    discovery.stream_state = b"SUNSHINE_SERVER_FREE"
    assert request(port, launch, auth, raw_response=True)[0] == 303
    assert sunshine.apps[1]["detached"] == game["detached"]
    assert sunshine.apps[1]["prep-cmd"] == game["prep-cmd"] + [bootstrap]

    key = bytes(settings["key"])
    now = int(time.time() * 1000)

    def setup_receipt(attempt, result):
        body = f"hub-cursor-v2-{attempt}-{result}"
        signature = hmac.digest(key, body.encode("ascii"), "sha256").hex()
        return {"type": "file", "name": f"{body}_{signature}.setup"}

    def report(mode, timestamp, signing_key=key):
        body = f"v2_{timestamp}_{mode}"
        tag = hmac.digest(signing_key, body.encode("ascii"), "sha256").hex()
        sunshine.cursor_reports = [{"type": "file", "name": f"{body}_{tag}.state"}]

    report("game", now, bytes(32))
    assert request(port, player, auth)[1]["mode"] is None
    report("game", now)
    wait_for(lambda: request(port, player, auth)[1]["checked_before_request_ms"] is not None)
    report("desktop", now + 1)
    wait_for(lambda: request(port, player, auth)[1]["mode"] == "desktop")
    assert request(port, player, auth)[1]["sample_at"] == now + 1
    sunshine.cursor_browse_failed = True
    wait_for(lambda: request(port, player, auth)[1] == {
        "enabled": True, "mode": "desktop", "sample_at": now + 1, "probe_version": "hub-cursor-v2",
        "checked_before_request_ms": None, "windowless": False, "setup_failed": False})
    sunshine.cursor_browse_failed = False
    wait_for(lambda: request(port, player, auth)[1]["checked_before_request_ms"] is not None)
    report("game", now)
    time.sleep(.15)
    assert request(port, player, auth)[1] == {
        "enabled": True, "mode": "desktop", "sample_at": now + 1, "probe_version": "hub-cursor-v2",
        "checked_before_request_ms": None, "windowless": False, "setup_failed": False}

    sunshine.cursor_reports = [setup_receipt(0, "failed")]
    assert request(port, endpoint, auth)[1]["setup_failed"]
    wait_for(lambda: request(port, player, auth)[1]["setup_failed"])
    assert request(port, launch, auth, raw_response=True)[0] == 303
    assert not sunshine.apps[0]["prep-cmd"]
    assert sunshine.apps[1]["prep-cmd"] == game["prep-cmd"]
    discovery.stream_state = b"SUNSHINE_SERVER_BUSY"
    retry = {"enabled": True, "retry": True}
    assert request(port, endpoint, auth, body=retry)[0] == 409
    discovery.stream_state = b"SUNSHINE_SERVER_FREE"
    assert request(port, endpoint, auth, body=retry) == (
        200, {"enabled": True, "mode": None, "windowless": False, "setup_failed": False})
    bootstrap_retry = sunshine.apps[0]["prep-cmd"][0]
    assert bootstrap_retry["do"] != bootstrap["do"] and bootstrap_retry["undo"] == bootstrap["undo"]
    assert not request(port, endpoint, auth)[1]["setup_failed"]

    discovery.stream_state = b"SUNSHINE_SERVER_BUSY"
    sunshine.cursor_reports.append(setup_receipt(1, "ready"))
    wait_for(lambda: request(port, player, auth)[1]["windowless"])
    assert request(port, launch, auth, raw_response=True)[0] == 303
    assert not json.loads(saved.read_text())[HOST_ID].get("windowless")
    assert sunshine.apps[0]["prep-cmd"] == [bootstrap_retry]
    discovery.stream_state = b"SUNSHINE_SERVER_FREE"
    assert request(port, launch, auth, raw_response=True)[0] == 303
    assert json.loads(saved.read_text())[HOST_ID]["windowless"]
    windowless = sunshine.apps[0]["prep-cmd"][0]
    assert windowless["do"] == ""
    detached = sunshine.apps[0]["detached"][:]
    assert len(detached) == 1 and detached[0].endswith('cursor-v2.exe" start')
    assert windowless["undo"] == bootstrap["undo"]
    assert sunshine.apps[1]["prep-cmd"] == game["prep-cmd"] + [windowless]
    assert sunshine.apps[1]["detached"] == game["detached"] + detached

    # A fresh transport can recover an abandoned plain Desktop before Sunshine
    # decides to resume it. Incomplete activity or a live worker preserves it.
    def offer(app=None):
        origin = {"Origin": f"http://127.0.0.1:{port}"}
        launch_path = f"/watch/desktop/{HOST_ID}" + (f"?app={app}" if app is not None else "")
        status, headers, _ = request(port, launch_path, auth, raw_response=True)
        assert status == 303
        status, body = request(port, headers["Location"], auth)
        assert status == 200
        page = re.search(rb'data-stream-page="([0-9a-f]{32})"', body)[1].decode()
        assert request(port, f"/watch/api/host/stream/webrtc?hubPage={page}", auth,
                       body={"sdp": "fixture"}, headers=origin, raw_response=True)[0] == 409
        assert request(port, "/api/stream-pages/leave", auth,
                       body={"page": page, "connected": False}, headers=origin)[0] == 200

    def closed():
        return sum(path == "/api/apps/close" for _, path, _ in sunshine.requests)

    initial = closed()
    prep = sunshine.stream_config.pop("global_prep_cmd")
    sunshine.on_close_app = lambda: setattr(discovery, "stream_state", b"SUNSHINE_SERVER_FREE")
    gateway.inspect_rtc_offer = lambda: None
    discovery.stream_state = b"SUNSHINE_SERVER_BUSY"
    discovery.current_game = 123
    connected_log = (
        b"[2026-01-01 13:00:00.000]: Info: Executing [Desktop]\n"
        b"[2026-01-01 13:00:01.000]: Info: New streaming session started [active sessions: 1]\n"
        b"[2026-01-01 13:00:02.000]: Info: CLIENT CONNECTED\n"
    )
    sunshine.stream_log = connected_log
    sunshine.cursor_reports = []
    offer()
    assert closed() == initial
    sunshine.stream_log += b"[2026-01-01 13:00:03.000]: Info: CLIENT DISCONNECTED\n"
    discovery.current_game = 456
    offer(456)
    assert closed() == initial
    discovery.current_game = 123
    report("unknown", int(time.time() * 1000))
    offer()
    assert closed() == initial
    sunshine.cursor_reports = []
    sunshine.cursor_browse_failed = True
    offer()
    assert closed() == initial
    sunshine.cursor_browse_failed = False
    sunshine.apps[0].setdefault("detached", []).append("user-desktop-command.exe")
    offer()
    assert closed() == initial
    sunshine.apps[0]["detached"].pop()
    received_offer = threading.Event()

    def check_recovered():
        assert discovery.stream_state == b"SUNSHINE_SERVER_FREE"
        assert sunshine.apps[0]["detached"] == detached
        assert sunshine.apps[0]["prep-cmd"] == [windowless]
        report("desktop", int(time.time() * 1000))
        received_offer.set()

    gateway.inspect_rtc_offer = check_recovered
    offer()
    assert received_offer.is_set() and closed() == initial + 1
    wait_for(lambda: request(port, player, auth)[1]["mode"] == "desktop")
    del gateway.inspect_rtc_offer
    del sunshine.on_close_app
    sunshine.stream_config["global_prep_cmd"] = prep

    sunshine.cursor_binary_present = False
    assert request(port, endpoint, auth)[1]["setup_failed"]
    assert request(port, launch, auth, raw_response=True)[0] == 303
    assert sunshine.apps[0]["prep-cmd"][0]["do"].startswith("powershell.exe ")
    assert not sunshine.apps[0]["detached"]
    assert json.loads(saved.read_text())[HOST_ID]["setup_attempt"] == 2
    del sunshine.cursor_binary_present

    assert request(port, endpoint, auth, body={"enabled": False}) == (
        200, {"enabled": False, "mode": None, "windowless": False, "setup_failed": False})
    assert not sunshine.apps[0]["detached"] and not sunshine.apps[0]["prep-cmd"]
    assert all(sunshine.apps[0][key] == value for key, value in previous.items())
    assert sunshine.apps.pop() == game
    del sunshine.cursor_reports
    del sunshine.cursor_browse_failed
    if previous_log is None:
        del sunshine.stream_log
    else:
        sunshine.stream_log = previous_log
    if previous_game is None:
        del discovery.current_game
    else:
        discovery.current_game = previous_game


def verify_legacy_cursor_migration(binary, env, port, auth, sunshine, discovery, directory):
    saved = directory / "automatic-mouse.json"
    key = bytes(range(32))
    saved.write_text(json.dumps({HOST_ID: {"key": list(key), "installed": True, "windowless": True}}))
    saved.chmod(0o600)

    def signed(body, extension):
        tag = hmac.digest(key, body.encode("ascii"), "sha256").hex()
        return {"type": "file", "name": f"{body}_{tag}.{extension}"}

    folder = hmac.digest(key, b"hub-cursor-v1-install-directory", "sha256").hex()[:32]
    old = f'"$(ProgramData)\\SunshineHubCursor-{folder}\\cursor.exe"'
    undo = {"do": "", "undo": f"{old} stop", "elevated": False}
    undo_elevated = {**undo, "do": f"{old} start"}
    custom = {"do": "prepare", "undo": "restore", "elevated": True}
    sunshine.apps[:] = [
        {"name": "Desktop", "prep-cmd": [undo], "detached": [f"{old} start"]},
        {"name": "Fixture Game", "elevated": True, "prep-cmd": [custom, undo_elevated],
         "detached": ["keep.exe"]},
    ]
    sunshine.cursor_legacy_present = True
    sunshine.cursor_binary_present = True
    legacy_ready = signed("hub-cursor-v1", "ready")
    sunshine.cursor_reports = [legacy_ready]
    sunshine.stream_config["file_apps"] = r"D:\Sunshine Config\apps.json"
    status_path = f"/api/hosts/{HOST_ID}/automatic-mouse"
    launch = f"/watch/desktop/{HOST_ID}?app=123"
    close = f"/api/hosts/{HOST_ID}/manage/session/end?confirm=1"
    proof = hmac.digest(key, b"hub-cursor-v2-cleanup", "sha256").hex()

    def start():
        status, headers, _ = request(port, launch, auth, raw_response=True)
        assert status == 303
        return headers["Location"]

    def finish_idle():
        assert request(port, close, auth, body={}) == (200, {"ok": True, "state": "free"})

    def acknowledged():
        return sunshine.apps[0]["prep-cmd"][0]["undo"].endswith(f" stop {proof}")

    with hub([binary], env, port):
        assert not request(port, status_path, auth)[1]["windowless"]
        player_url = start()
        assert sunshine.apps[0]["detached"] == [f"{old} start"]
        assert sunshine.apps[0]["prep-cmd"][0] == undo
        assert sunshine.apps[0]["prep-cmd"][1]["do"].startswith("powershell.exe ")
        assert sunshine.apps[1]["prep-cmd"] == [custom, undo_elevated]
        assert json.loads(saved.read_text())[HOST_ID]["cleanup_apps_file"] == sunshine.stream_config["file_apps"]

        player = "/watch/cursor-state?hostId=" + parse_qs(urlsplit(player_url).query)["hostId"][0]
        discovery.stream_state = b"SUNSHINE_SERVER_BUSY"
        now = int(time.time() * 1000)
        legacy_sample = signed(f"{now}_desktop", "state")
        current_sample = signed(f"v2_{now - 1}_game", "state")
        sunshine.cursor_reports = [legacy_ready, legacy_sample]
        wait_for(lambda: request(port, player, auth)[1].get("probe_version") == "hub-cursor-v1")
        sunshine.cursor_reports.append(current_sample)
        wait_for(lambda: request(port, player, auth)[1].get("probe_version") == "hub-cursor-v2")
        live = request(port, player, auth)[1]
        assert (live["sample_at"], live["mode"]) == (now - 1, "game")
        assert not json.loads(saved.read_text())[HOST_ID]["windowless"]
        ready = signed("hub-cursor-v2-0-ready", "setup")
        sunshine.cursor_reports.append(ready)
        start()
        assert sunshine.apps[0]["detached"] == [f"{old} start"]
        discovery.stream_state = b"SUNSHINE_SERVER_FREE"

        sunshine.reject_cursor_app = "Fixture Game"
        finish_idle()
        assert sunshine.apps[0]["detached"][0].endswith('cursor-v2.exe" start')
        assert sunshine.apps[1]["prep-cmd"] == [custom, undo_elevated]
        assert not json.loads(saved.read_text())[HOST_ID]["windowless"]
        assert not acknowledged()

        del sunshine.reject_cursor_app
        sunshine.stream_config["global_prep_cmd"] = json.dumps([{"do": f"{old} start"}])
        finish_idle()
        assert json.loads(saved.read_text())[HOST_ID]["windowless"]
        assert sunshine.apps[0]["detached"][0].endswith('cursor-v2.exe" start')
        assert sunshine.apps[1]["prep-cmd"][0] == custom
        assert sunshine.apps[1]["prep-cmd"][1]["do"].endswith('cursor-v2.exe" start')
        assert sunshine.apps[1]["detached"] == ["keep.exe"]
        assert not acknowledged()

        del sunshine.stream_config["global_prep_cmd"]
        status, page_html = request(port, player_url, auth)
        assert status == 200
        page = re.search(rb'data-stream-page="([0-9a-f]{32})"', page_html)[1].decode()
        discovery.stream_state = b"SUNSHINE_SERVER_BUSY"
        discovery.current_game = 123
        sunshine.on_close_app = lambda: setattr(discovery, "stream_state", b"SUNSHINE_SERVER_FREE")
        body = {"page": page, "connected": True}
        assert request(port, "/api/stream-pages/touch", auth, body=body)[0] == 200
        assert request(port, "/api/stream-pages/leave", auth, body=body)[0] == 200
        wait_for(acknowledged, wait_seconds=12)
        assert sunshine.apps[0]["detached"][0].endswith('cursor-v2.exe" start')
        sunshine.cursor_legacy_present = False
        sunshine.cursor_reports = [ready]
        finish_idle()
        assert "cleanup_apps_file" not in json.loads(saved.read_text())[HOST_ID]


def verify_ipv6(binary, directory):
    class DiscoveryV6(ThreadingHTTPServer):
        address_family = socket.AF_INET6

    class SunshineV6(SunshineTLS):
        address_family = socket.AF_INET6

    directory.mkdir()
    ssl_context, _ = certificate(directory, "sunshine")
    config = directory / "hub.json"
    with socket.socket(socket.AF_INET6) as sock:
        sock.bind(("::1", 0))
        port = sock.getsockname()[1]
    config.write_text(json.dumps({"bind": "::1", "port": port, "networks": [],
                                  "ipv6_networks": ["::1/128"], "scan": False, "mdns": False}))
    env = {name: value for name, value in os.environ.items() if not name.startswith("HUB_")}
    env["HUB_CONFIG"] = str(config)
    origin = {"Origin": f"http://[::1]:{port}"}

    def send(path, **kwargs):
        return request(port, path, address="::1", headers=origin, **kwargs)

    with (background(DiscoveryV6(("::1", 48989), Fixture)) as discovery,
          background(SunshineV6(("::1", 48990), Fixture)) as sunshine,
          background(ThreadingHTTPServer(("127.0.0.1", 47989), Fixture))):
        sunshine.context = ssl_context
        with hub([binary], env, port, address="::1", check_binary=binary):
            assert send("/")[0] == 200
            preferences = {"mdns": True, "scan": False, "auto_networks": False,
                           "scan_interface": None, "networks": []}
            status, saved = send("/api/discovery", body=preferences)
            assert status == 200 and saved["mdns"] and saved["ipv6_configured"]
            assert saved["configured_networks"] == []
            assert send("/api/discovery", body={**preferences, "scan": True})[0] == 400
            assert send("/api/discovery", body={"mdns": True, "scan": True})[0] == 400
            status, host = send("/api/hosts", body={"address": "[::1]", "port": discovery.server_port})
            assert status == 200 and host["ip"] == "::1", (status, host)
            assert host["connect_address"] == "[::1]:48989"
            assert host["web_ui_port"] == sunshine.server_port
            login = {"username": "sunshine", "password": "fixture-password"}
            assert send(SETTINGS, body=login) == (200, {"ok": True, "configured": True})
            status, pairings = send(PAIR_PATH)
            assert status == 200 and pairings["pairings"][0]["id"] == PAIR_ID, pairings

        with hub([binary], env, port, address="::1"):
            assert send("/api/discovery")[1]["mdns"]
            hosts = send("/api/hosts")[1]["hosts"]
            assert [host["connect_address"] for host in hosts] == ["[::1]:48989"]
            assert send("/api/discovery", body={
                "mdns": False, "scan": False, "networks": ["127.0.0.1/32"]
            })[0] == 200
            assert send("/api/scan", body={}) == (202, {"started": True})
            wait_for(lambda: send("/api/hosts")[1]["last_scan"])
            host = send("/api/hosts")[1]["hosts"][0]
            assert host["ip"] == "::1" and host["online"]
            assert send(PAIR_PATH)[0] == 200

            discovery.shutdown()
            discovery.server_close()
            assert send("/api/scan", body={}) == (202, {"started": True})
            wait_for(lambda: send("/api/hosts")[1]["hosts"][0]["ip"] == "127.0.0.1")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=lambda path: str(Path(path).resolve()))
    parser.add_argument("--legacy-dir", type=Path)
    opts = parser.parse_args()
    old_command = [sys.executable, opts.legacy_dir.resolve() / "hub.py"] if opts.legacy_dir else None
    with tempfile.TemporaryDirectory(prefix="moonlight-compatibility-") as temp:
        verify(opts.binary, old_command, Path(temp))
        verify_sunshine_setup(opts.binary, Path(temp) / "initialization")
        verify_ipv6(opts.binary, Path(temp) / "ipv6")
