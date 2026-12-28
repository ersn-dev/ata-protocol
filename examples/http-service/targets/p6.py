"""Faulty target P6: reading a draft after a rejected publish closes the connection without a
response, so the main scenario's last point is never produced (driver-level missing
observation: the driver reports a scenario failure)."""

from k import DROP, Service, main


class P6(Service):
    def __init__(self):
        super().__init__()
        self.rejected = set()

    def untitled(self, draft):
        self.rejected.add(draft["id"])
        return super().untitled(draft)

    def read(self, draft_id, data):
        if draft_id in self.rejected:
            return DROP
        return super().read(draft_id, data)


if __name__ == "__main__":
    main(P6())
