"""Batch transcript workload: substitute the absolute fixture directory for $root
and the process ID for $pid. Compare one reply per request, in order.
"""


def twice(n):
    print(n)
    return n * 2
