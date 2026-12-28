"""Faulty target P4: marks the draft published before checking its title, so a rejected
publish leaves it looking published (the main scenario's third point)."""

from k import Service, main


class P4(Service):
    def untitled(self, draft):
        draft["status"] = "published"
        return super().untitled(draft)


if __name__ == "__main__":
    main(P4())
