"""Target implementation of the payroll business-day module: ordinal arithmetic, whole weeks at once."""

import calendar
import datetime

_MAX_ORDINAL = datetime.date.max.toordinal()


def _open(ordinal, closed):
    return (ordinal - 1) % 7 < 5 and ordinal not in closed


def _closed(holidays):
    return {h.toordinal() for h in holidays}


def is_business_day(day, holidays=()):
    return _open(day.toordinal(), _closed(holidays))


def add_business_days(day, count, holidays=()):
    if count < 0:
        raise ValueError("count must not be negative")
    closed, ordinal = _closed(holidays), day.toordinal()
    if ordinal + count > _MAX_ORDINAL:
        raise OverflowError("date value out of range")
    while count:
        ordinal += 1
        if ordinal > _MAX_ORDINAL:
            raise OverflowError("date value out of range")
        count -= _open(ordinal, closed)
    return datetime.date.fromordinal(ordinal)


def business_days_between(start, end, holidays=()):
    """Business days in [start, end)."""
    if end < start:
        raise ValueError("end before start")
    a, b = start.toordinal(), end.toordinal()
    weeks, rest = divmod(b - a, 7)
    days = weeks * 5 + sum((a + 7 * weeks + i - 1) % 7 < 5 for i in range(rest))
    return days - sum(a <= h < b and (h - 1) % 7 < 5 for h in _closed(holidays))


def month_end(day):
    """Last business day of the month containing `day`."""
    last = day.replace(day=calendar.monthrange(day.year, day.month)[1])
    return last - datetime.timedelta(days=max(0, last.weekday() - 4))
