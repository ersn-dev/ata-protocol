"""Business-day arithmetic for a payroll office (H12 original). Weekends and listed holidays
are closed; holidays are `datetime.date`s."""

import datetime

ONE_DAY = datetime.timedelta(days=1)


def is_business_day(day, holidays=()):
    return day.weekday() < 5 and day not in holidays


def add_business_days(day, count, holidays=()):
    if count < 0:
        raise ValueError("count must not be negative")
    while count:
        day += ONE_DAY
        if is_business_day(day, holidays):
            count -= 1
    return day


def business_days_between(start, end, holidays=()):
    """Business days in [start, end)."""
    if end < start:
        raise ValueError("end before start")
    days = 0
    while start < end:
        days += is_business_day(start, holidays)
        start += ONE_DAY
    return days


def month_end(day):
    """Last business day of the month containing `day`."""
    first_next = (day.replace(day=28) + datetime.timedelta(days=4)).replace(day=1)
    last = first_next - ONE_DAY
    while last.weekday() >= 5:
        last -= ONE_DAY
    return last
