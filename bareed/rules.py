"""Case-insensitive mailbox rules. The preview and the worker share this evaluator."""

import re
from functools import lru_cache

FIELDS = {"subject", "sender", "to", "cc", "body", "category", "attachments", "importance"}
OPERATORS = {"contains", "equals", "starts with", "ends with", "wildcard"}
ACTIONS = {"mark read", "mark unread", "flag", "categorize", "move"}


class InvalidRule(ValueError):
    """A rule cannot be evaluated with the supplied fields."""


def clean_text(value, limit=256):
    if not isinstance(value, str) or not (0 < len(value.strip()) <= limit):
        raise ValueError(f"Enter text between 1 and {limit} characters.")
    return value.strip()


def validate(rule):
    if not isinstance(rule, dict):
        raise InvalidRule("Enter a rule.")
    clean_text(rule.get("name"), 100)
    if rule.get("mode") not in {"all", "any"}:
        raise ValueError("Choose All or Any.")
    for key in ("conditions", "exceptions", "actions"):
        items = rule.get(key, [])
        if not isinstance(items, list) or len(items) > 24 or (not items and key != "exceptions"):
            raise ValueError(f"Check the number of {key}.")
        for item in items:
            if not isinstance(item, dict):
                raise InvalidRule(f"Invalid {key}.")
            if key == "actions":
                if item.get("type") not in ACTIONS:
                    raise ValueError("Unknown action.")
                if item["type"] in {"move", "categorize"}:
                    clean_text(item.get("value"), 512)
            else:
                if item.get("field") not in FIELDS or item.get("op") not in OPERATORS:
                    raise ValueError("Unknown condition.")
                clean_text(item.get("value"))
    for key in ("enabled", "stop"):
        if not isinstance(rule.get(key), bool):
            raise InvalidRule(f"Choose a value for {key}.")
    return {
        key: rule.get(key, [])
        for key in ("name", "mode", "conditions", "exceptions", "actions", "enabled", "stop")
    }


@lru_cache(maxsize=512)
def wildcard(pattern):
    # Atomic groups commit to the earliest match for interior star segments.
    # This gives shell-style matching without exponential regex backtracking.
    parts = re.split(r"\*+", pattern)
    segments = ["".join("." if c == "?" else re.escape(c) for c in part) for part in parts]
    if len(segments) == 1:
        return re.compile(segments[0], re.DOTALL)
    middle = "".join("(?>.*?" + s + ")" for s in segments[1:-1])
    return re.compile(segments[0] + middle + ".*" + segments[-1], re.DOTALL)


def values(message, field):
    def addresses(records):
        return [record.get("emailAddress", {}).get("address", "") for record in records]

    if field == "sender":
        return addresses([message.get("from") or {}])
    if field in {"to", "cc"}:
        return addresses(message.get(field + "Recipients", []))
    if field == "body":
        return [(message.get("body") or {}).get("content", "")]
    if field == "category":
        return message.get("categories", [])
    if field == "attachments":
        return ["yes" if message.get("hasAttachments") else "no"]
    return [message.get(field) or ""]


def matches(condition, message):
    needle = condition["value"].strip().casefold()

    def compare(value):
        value = value.casefold()
        match condition["op"]:
            case "wildcard":
                return bool(wildcard(needle).fullmatch(value))
            case "equals":
                return value == needle
            case "starts with":
                return value.startswith(needle)
            case "ends with":
                return value.endswith(needle)
            case "contains":
                return needle in value
        return False

    return any(compare(v) for v in values(message, condition["field"]))


def evaluate(rules, message):
    trace, actions = [], []
    stopped = False
    for rule in rules:
        tests = []
        if stopped:
            reason = "Skipped by an earlier stop"
        elif not rule["enabled"]:
            reason = "Disabled"
        else:
            for c in rule["conditions"]:
                tests.append({**c, "matched": matches(c, message)})
            passed = (all if rule["mode"] == "all" else any)(t["matched"] for t in tests)
            exceptions = [
                {**c, "matched": matches(c, message), "exception": True} for c in rule.get("exceptions", [])
            ]
            tests.extend(exceptions)
            if not passed:
                reason = "Conditions did not match"
            elif any(t["matched"] for t in exceptions):
                reason = "An exception matched"
            else:
                reason = "Matched"
                actions.extend({**a, "rule": rule["name"]} for a in rule["actions"])
                stopped = rule["stop"]
        trace.append({"rule": rule["name"], "reason": reason, "tests": tests})
    return {"trace": trace, "actions": actions}
