"""Faulty target P3: changes a preserved header (`content-type` gains a charset parameter)."""

from k import Service, main


class P3(Service):
    content_type = "application/json; charset=utf-8"


if __name__ == "__main__":
    main(P3())
