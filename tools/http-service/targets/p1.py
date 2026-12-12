"""Faulty target P1: still answers 500 for an untitled draft (the must-change is not made)."""

from k import Service, main


class P1(Service):
    def untitled(self, draft):
        return 500, {"error": "draft has no title"}, ()


if __name__ == "__main__":
    main(P1())
