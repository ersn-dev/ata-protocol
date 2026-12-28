"""Reference target implementation (K) for the drafts HTTP API.

Implements the migrated contract: untitled publish returns 422 rather than 500.
Variant targets p1-p6 subclass `Service` to introduce controlled defects.
"""

import http.server
import json
import re
import sys
import threading

DROP = None
MISSING_DRAFT = (404, {"error": "no such draft"}, ())
ROUTE_TABLE = (
    ("POST", re.compile(r"/drafts"), "create"),
    ("GET", re.compile(r"/drafts/([0-9]+)"), "read"),
    ("PATCH", re.compile(r"/drafts/([0-9]+)"), "patch"),
    ("POST", re.compile(r"/drafts/([0-9]+)/publish"), "publish"),
)


def _already_published():
    return 409, {"error": "draft already published"}, ()


def _parse_json_object(raw):
    if not raw:
        return {}
    try:
        parsed = json.loads(raw)
    except ValueError:
        return None
    return parsed if isinstance(parsed, dict) else None


class Service:
    """In-memory drafts store returning `(status, payload, extra_headers)` or `DROP`."""

    content_type = "application/json"

    def __init__(self):
        self._guard = threading.Lock()
        self._records = {}
        self._seq = 0
        self._req_counter = 0

    def request_id(self):
        with self._guard:
            self._req_counter += 1
            return f"req-{self._req_counter}"

    def create(self, data):
        with self._guard:
            self._seq += 1
            record = dict(
                id=self._seq,
                title=data.get("title"),
                body=data.get("body", ""),
                status="draft",
            )
            self._records[self._seq] = record
        loc = f"/drafts/{record['id']}"
        return 201, record, (("location", loc),)

    def read(self, draft_id, data):
        record = self._records.get(draft_id)
        if record is None:
            return MISSING_DRAFT
        return 200, record, ()

    def patch(self, draft_id, data):
        record = self._records.get(draft_id)
        if record is None:
            return MISSING_DRAFT
        if record["status"] != "draft":
            return _already_published()
        for key in ("title", "body"):
            if key in data:
                record[key] = data[key]
        return 200, record, ()

    def publish(self, draft_id, data):
        record = self._records.get(draft_id)
        if record is None:
            return MISSING_DRAFT
        if record["status"] == "published":
            return _already_published()
        if not record["title"]:
            return self.untitled(record)
        record["status"] = "published"
        return 200, record, ()

    def untitled(self, draft):
        return 422, {"error": "draft has no title"}, ()


def handler_for(service):
    class DraftsHandler(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, fmt, *args):
            sys.stderr.write(f"k-target: {fmt % args}\n")

        def _route(self):
            size = int(self.headers.get("content-length") or 0)
            body_bytes = self.rfile.read(size)
            for verb, regex, action in ROUTE_TABLE:
                hit = regex.fullmatch(self.path)
                if verb == self.command and hit:
                    obj = _parse_json_object(body_bytes)
                    if obj is None:
                        return 400, {"error": "invalid JSON"}, ()
                    ids = [int(group) for group in hit.groups()]
                    return getattr(service, action)(*ids, obj)
            return 404, {"error": "not found"}, ()

        def _handle(self):
            outcome = self._route()
            if outcome is DROP:
                self.close_connection = True
                return
            code, obj, extra_headers = outcome
            encoded = json.dumps(obj, separators=(",", ":")).encode()
            headers = [
                ("content-type", service.content_type),
                ("content-length", str(len(encoded))),
                ("x-request-id", service.request_id()),
                *extra_headers,
            ]
            self.send_response(code)
            for key, val in headers:
                self.send_header(key, val)
            self.end_headers()
            self.wfile.write(encoded)

        do_GET = _handle
        do_POST = _handle
        do_PATCH = _handle

    return DraftsHandler


def main(service=None):
    svc = service if service is not None else Service()
    httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler_for(svc))
    port = httpd.server_address[1]
    sys.stdout.write(f"{port}\n")
    sys.stdout.flush()
    try:
        httpd.serve_forever()
    finally:
        httpd.server_close()


if __name__ == "__main__":
    main()
