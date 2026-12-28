"""Target K of the drafts service: the correct target. Standard library only.

Same routes, bodies and headers as the original, except that publishing a draft without a
title is a client error (422) instead of a server error (500); this is the approved
`must-change`. The faulty targets P1-P6 subclass `Service` and change one behavior each.

Started with no arguments, it serves on a loopback port and prints that port as the first
line of stdout.
"""

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import re
import sys
import threading

ROUTES = (
    ("POST", re.compile(r"/drafts"), "create"),
    ("GET", re.compile(r"/drafts/([0-9]+)"), "read"),
    ("PATCH", re.compile(r"/drafts/([0-9]+)"), "patch"),
    ("POST", re.compile(r"/drafts/([0-9]+)/publish"), "publish"),
)
NOT_FOUND = (404, {"error": "no such draft"}, ())
DROP = None  # a handler result that closes the connection without a response


class Service:
    """The drafts logic; every operation returns (status, payload, extra headers) or DROP."""

    content_type = "application/json"

    def __init__(self):
        self.lock = threading.Lock()
        self.drafts = {}
        self.ids = 0
        self.requests = 0

    def request_id(self):
        with self.lock:
            self.requests += 1
            return f"req-{self.requests}"

    def create(self, data):
        with self.lock:
            self.ids += 1
            draft = {"id": self.ids, "title": data.get("title"), "body": data.get("body", ""), "status": "draft"}
            self.drafts[self.ids] = draft
        return 201, draft, (("location", f"/drafts/{draft['id']}"),)

    def read(self, draft_id, data):
        draft = self.drafts.get(draft_id)
        return NOT_FOUND if draft is None else (200, draft, ())

    def patch(self, draft_id, data):
        draft = self.drafts.get(draft_id)
        if draft is None:
            return NOT_FOUND
        if draft["status"] != "draft":
            return 409, {"error": "draft already published"}, ()
        for field in ("title", "body"):
            if field in data:
                draft[field] = data[field]
        return 200, draft, ()

    def publish(self, draft_id, data):
        draft = self.drafts.get(draft_id)
        if draft is None:
            return NOT_FOUND
        if draft["status"] == "published":
            return 409, {"error": "draft already published"}, ()
        if not draft["title"]:
            return self.untitled(draft)
        draft["status"] = "published"
        return 200, draft, ()

    def untitled(self, draft):
        return 422, {"error": "draft has no title"}, ()


def handler_for(service):
    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, format, *args):
            sys.stderr.write("drafts-target: " + (format % args) + "\n")

        def dispatch(self):
            length = int(self.headers.get("content-length") or 0)
            raw = self.rfile.read(length)
            for method, pattern, name in ROUTES:
                match = pattern.fullmatch(self.path)
                if method == self.command and match:
                    try:
                        data = json.loads(raw) if raw else {}
                    except ValueError:
                        data = None
                    if not isinstance(data, dict):
                        return 400, {"error": "invalid JSON"}, ()
                    args = [int(g) for g in match.groups()]
                    return getattr(service, name)(*args, data)
            return 404, {"error": "not found"}, ()

        def respond(self):
            result = self.dispatch()
            if result is DROP:
                self.close_connection = True
                return
            status, payload, extra = result
            body = json.dumps(payload, separators=(",", ":")).encode("utf-8")
            self.send_response(status)
            self.send_header("content-type", service.content_type)
            self.send_header("content-length", str(len(body)))
            self.send_header("x-request-id", service.request_id())
            for name, value in extra:
                self.send_header(name, value)
            self.end_headers()
            self.wfile.write(body)

        do_GET = do_POST = do_PATCH = respond

    return Handler


def main(service=None):
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler_for(service or Service()))
    print(server.server_address[1], flush=True)
    server.serve_forever()


if __name__ == "__main__":
    main()
