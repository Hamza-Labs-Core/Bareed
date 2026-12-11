from datetime import UTC, date, datetime, time
from zoneinfo import ZoneInfo, ZoneInfoNotFoundError

from dateutil import rrule
from tzlocal.windows_tz import tz_win, win_tz

DAYS = ("monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday")
INDEX = {"first": 1, "second": 2, "third": 3, "fourth": 4, "last": -1}
FREQUENCIES = {
    "daily": rrule.DAILY,
    "weekly": rrule.WEEKLY,
    "absoluteMonthly": rrule.MONTHLY,
    "relativeMonthly": rrule.MONTHLY,
    "absoluteYearly": rrule.YEARLY,
    "relativeYearly": rrule.YEARLY,
}


def zone(name):
    try:
        return ZoneInfo(win_tz.get(name, name))
    except (ZoneInfoNotFoundError, ValueError, TypeError) as e:
        raise ValueError("Choose a valid time zone for the series.") from e


def instant(part):
    value = datetime.fromisoformat(part["dateTime"])
    return value if value.tzinfo else value.replace(tzinfo=zone(part.get("timeZone") or "UTC"))


def number(value, low, high=None):
    if isinstance(value, bool) or not isinstance(value, int) or value < low or (high and value > high):
        raise ValueError("Invalid number in recurrence pattern.")
    return value


def prepare(value, raw):
    if raw is None:
        value["recurrence"] = None
        return
    p, r = raw["pattern"], raw["range"]
    kind = p["type"]
    if kind not in FREQUENCIES:
        raise ValueError("Unknown recurrence pattern.")
    tz = zone(r.get("recurrenceTimeZone") or value["start"].get("timeZone") or "UTC")
    graph_zone = tz_win.get(tz.key, tz.key)
    for field in ("start", "end"):
        local = instant(value[field]).astimezone(tz)
        value[field] = {"dateTime": local.replace(tzinfo=None).isoformat(), "timeZone": graph_zone}
    start = instant(value["start"]).astimezone(tz).date()
    pattern = {"type": kind, "interval": number(p["interval"], 1)}
    if kind == "weekly" or kind.startswith("relative"):
        days = p["daysOfWeek"]
        if not isinstance(days, list) or not days or any(d not in DAYS for d in days):
            raise ValueError("Select at least one weekday.")
        pattern["daysOfWeek"] = list(dict.fromkeys(days))
    if kind == "weekly":
        first = p.get("firstDayOfWeek", "sunday")
        if first not in DAYS:
            raise ValueError("Invalid first day of week.")
        pattern["firstDayOfWeek"] = first
    if kind.startswith("relative"):
        index = p.get("index", "first")
        if index not in INDEX:
            raise ValueError("Choose a week of the month.")
        pattern["index"] = index
    if kind.startswith("absolute"):
        pattern["dayOfMonth"] = number(p["dayOfMonth"], 1, 31)
    if kind.endswith("Yearly"):
        pattern["month"] = number(p["month"], 1, 12)
    span = {"type": r["type"], "startDate": start.isoformat(), "recurrenceTimeZone": graph_zone}
    if r["type"] == "endDate":
        end = date.fromisoformat(r["endDate"])
        if end < start:
            raise ValueError("The series must end on or after its start date.")
        span["endDate"] = end.isoformat()
    elif r["type"] == "numbered":
        span["numberOfOccurrences"] = number(r["numberOfOccurrences"], 1)
    elif r["type"] != "noEnd":
        raise ValueError("Choose how the series ends.")
    value["recurrence"] = {"pattern": pattern, "range": span}


def as_utc(dt):
    return {"dateTime": dt.astimezone(UTC).replace(tzinfo=None).isoformat(), "timeZone": "UTC"}


def visible(master, after, before):
    rec = master.get("recurrence")
    if not rec:
        yield master
        return
    p, r = rec["pattern"], rec["range"]
    tz = zone(r["recurrenceTimeZone"])
    start = instant(master["start"]).astimezone(tz)
    duration = instant(master["end"]).astimezone(tz) - start
    kwargs = {"dtstart": start, "interval": p["interval"]}
    if "daysOfWeek" in p:
        kwargs["byweekday"] = [DAYS.index(d) for d in p["daysOfWeek"]]
    if "firstDayOfWeek" in p:
        kwargs["wkst"] = DAYS.index(p["firstDayOfWeek"])
    if "index" in p:
        kwargs["bysetpos"] = INDEX[p["index"]]
    if "dayOfMonth" in p:
        kwargs.update(bymonthday=(p["dayOfMonth"], -1), bysetpos=1)
    if "month" in p:
        kwargs["bymonth"] = p["month"]
    freq = FREQUENCIES[p["type"]]
    if freq in (rrule.MONTHLY, rrule.YEARLY) and p["interval"] > 1:
        # Outlook starts the interval at the first eligible month or year in the range.
        first = next(iter(rrule.rrule(freq, **{**kwargs, "interval": 1, "count": 1})), None)
        if first is None:
            return
        kwargs["dtstart"] = first
    if r["type"] == "numbered":
        kwargs["count"] = r["numberOfOccurrences"]
    if r["type"] == "endDate":
        kwargs["until"] = datetime.combine(date.fromisoformat(r["endDate"]), time.max, tzinfo=tz).astimezone(
            UTC
        )
    series = rrule.rrule(freq, **kwargs)
    overrides = master.get("overrides", {})

    def occurrence(day, fields):
        return {
            **{k: v for k, v in master.items() if k not in ("overrides", "recurrence")},
            **fields,
            "type": "exception" if day in overrides else "occurrence",
            "occurrenceDate": day,
            "seriesMasterId": master["id"],
        }

    for dt in series.between(after - duration, before, inc=True):
        day = dt.date().isoformat()
        if day not in overrides:
            yield occurrence(day, {"start": as_utc(dt), "end": as_utc(dt + duration)})
    for day, fields in overrides.items():
        if fields and instant(fields["end"]) >= after and instant(fields["start"]) <= before:
            original = datetime.combine(date.fromisoformat(day), start.timetz()).replace(microsecond=0)
            if original in series:
                yield occurrence(day, fields)
