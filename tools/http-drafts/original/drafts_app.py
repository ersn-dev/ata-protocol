"""Drafts service, the original program of the http-drafts tool. Standard library only.

    POST /drafts               {"title"?, "body"} -> 201 draft, Location /drafts/<id>
    GET  /drafts/<id>          -> 200 draft | 404
    PATCH /drafts/<id>         {"title"} -> 200 draft | 404 | 409 once published
    POST /drafts/<id>/publish  -> 200 published draft | 404 | 409 already published
                                  | 500 when the draft has no title (the known defect)

Ids and `x-request-id` values count from 1 in each process, so a fresh process replays the
same responses. Started with no arguments, it serves on a loopback port and prints that port
as the first line of stdout.
"""

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import re
import sys
import threading


class Store:
    def __init__(self):
        self.lock = threading.Lock()
        self.drafts = {}
        self.next_id = 1
        self.next_request = 1

    def request_id(self):
        with self.lock:
            rid = self.next_request
            self.next_request += 1
        return f"req-{rid}"


class NoTitle(Exception):
    pass


STORE = Store()
DRAFT = re.compile(r"/drafts/([0-9]+)")
PUBLISH = re.compile(r"/drafts/([0-9]+)/publish")


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, format, *args):
        sys.stderr.write("drafts: " + (format % args) + "\n")

    def reply(self, status, payload, extra=()):
        data = json.dumps(payload, separators=(",", ":")).encode("utf-8")
        self.send_response(status)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(data)))
        self.send_header("x-request-id", STORE.request_id())
        for name, value in extra:
            self.send_header(name, value)
        self.end_headers()
        self.wfile.write(data)

    def payload(self):
        length = int(self.headers.get("content-length") or 0)
        data = json.loads(self.rfile.read(length) or b"{}")
        if not isinstance(data, dict):
            raise ValueError("expected a JSON object")
        return data

    def do_POST(self):
        try:
            if self.path == "/drafts":
                return self.create(self.payload())
            match = PUBLISH.fullmatch(self.path)
            if match:
                return self.publish(int(match.group(1)))
            self.reply(404, {"error": "not found"})
        except ValueError:
            self.reply(400, {"error": "invalid JSON"})
        except NoTitle as exc:
            self.reply(500, {"error": str(exc)})

    def do_GET(self):
        match = DRAFT.fullmatch(self.path)
        draft = STORE.drafts.get(int(match.group(1))) if match else None
        if draft is None:
            return self.reply(404, {"error": "no such draft"})
        self.reply(200, draft)

    def do_PATCH(self):
        match = DRAFT.fullmatch(self.path)
        draft = STORE.drafts.get(int(match.group(1))) if match else None
        if draft is None:
            return self.reply(404, {"error": "no such draft"})
        try:
            changes = self.payload()
        except ValueError:
            return self.reply(400, {"error": "invalid JSON"})
        if draft["status"] != "draft":
            return self.reply(409, {"error": "draft already published"})
        if "title" in changes:
            draft["title"] = changes["title"]
        if "body" in changes:
            draft["body"] = changes["body"]
        self.reply(200, draft)

    def create(self, data):
        with STORE.lock:
            draft_id = STORE.next_id
            STORE.next_id += 1
            draft = {"id": draft_id, "title": data.get("title"), "body": data.get("body", ""), "status": "draft"}
            STORE.drafts[draft_id] = draft
        self.reply(201, draft, [("location", f"/drafts/{draft_id}")])

    def publish(self, draft_id):
        draft = STORE.drafts.get(draft_id)
        if draft is None:
            return self.reply(404, {"error": "no such draft"})
        if draft["status"] == "published":
            return self.reply(409, {"error": "draft already published"})
        if not draft["title"]:
            raise NoTitle("draft has no title")
        draft["status"] = "published"
        self.reply(200, draft)


def main():
    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    print(server.server_address[1], flush=True)
    server.serve_forever()


if __name__ == "__main__":
    main()
