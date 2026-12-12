"""Faulty target P2: answers 422 for an untitled draft, but with a different body."""

from k import Service, main


class P2(Service):
    def untitled(self, draft):
        return 422, {"error": "title is required"}, ()


if __name__ == "__main__":
    main(P2())
