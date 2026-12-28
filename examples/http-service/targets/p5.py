"""Target P5: correct except for the `x-request-id` format (random UUIDs), of which the contract
checks only the type; it must pass."""

import uuid

from k import Service, main


class P5(Service):
    def request_id(self):
        return str(uuid.uuid4())


if __name__ == "__main__":
    main(P5())
