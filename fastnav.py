#!/usr/bin/env python3
"""FastNav — compact element snapshots + batched, safety-gated action plans.

Stdlib only. Reads HTML text (local file or string), never drives a browser,
never touches the network. See ARCHITECTURE.md for the design and README.md
for usage.

Core idea (Skyvern-style): instead of feeding an AI a screenshot or the full
DOM, feed it a tiny indexed list of actionable elements (@e1, @e2, ...),
then batch its chosen actions into one validated plan JSON.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import re
import statistics
import sys
import time
from dataclasses import dataclass, field
from html.parser import HTMLParser
from pathlib import Path

__all__ = [
    "Element", "Snapshot", "parse_html",
    "SelectorCache",
    "SafetyError", "build_plan", "check_safety",
    "wait_for_stable",
    "benchmark_file", "main",
    "render_compact", "find_elements", "render_find", "diff_snapshots",
    "render_diff", "observe", "ActionCache",
]

INTERACTIVE_TAGS = {"a", "button", "input", "select", "textarea", "form"}
HEADING_TAGS = {"h1", "h2", "h3", "h4", "h5", "h6"}
KEPT_TAGS = INTERACTIVE_TAGS | HEADING_TAGS
KEPT_ATTRS = ("href", "type", "name", "placeholder", "aria-label", "id")
VOID_TAGS = {"input", "br", "img", "hr", "meta", "link", "area", "base",
             "col", "embed", "source", "track", "wbr"}
SKIP_CONTENT_TAGS = {"script", "style", "noscript", "svg", "template"}
TEXT_LIMIT = 80
HREF_LIMIT = 120


def _norm(text: str) -> str:
    return re.sub(r"\s+", " ", text or "").strip()


def _truncate(text: str, limit: int = TEXT_LIMIT) -> str:
    text = _norm(text)
    return text if len(text) <= limit else text[: limit - 1].rstrip() + "…"


def _css_escape(value: str) -> str:
    return value.replace("\\", "\\\\").replace('"', '\\"')


# --------------------------------------------------------------------------
# Snapshot model
# --------------------------------------------------------------------------

@dataclass
class Element:
    ref: str                 # "@e7"
    tag: str
    text: str = ""
    attrs: dict = field(default_factory=dict)
    selector: str = ""
    signature: str = ""

    def label(self) -> str:
        """Human/model-facing label: visible text, else placeholder/aria/name."""
        return (self.text or self.attrs.get("aria-label")
                or self.attrs.get("placeholder") or self.attrs.get("name") or "")

    def render(self) -> str:
        parts = [self.ref, f"[{self.tag}]"]
        label = self.label()
        if label:
            parts.append(json.dumps(_truncate(label), ensure_ascii=False))
        for key in ("href", "type", "name", "placeholder", "aria-label"):
            if key in self.attrs and not (key in ("placeholder", "aria-label")
                                          and self.attrs[key] == label):
                val = self.attrs[key]
                if key == "href":
                    val = _truncate(val, HREF_LIMIT)
                parts.append(f"{key}={json.dumps(val, ensure_ascii=False)}")
        return " ".join(parts)

    def to_dict(self) -> dict:
        return {"ref": self.ref, "tag": self.tag, "text": self.text,
                "attrs": dict(self.attrs), "selector": self.selector,
                "signature": self.signature}


@dataclass
class Snapshot:
    elements: list = field(default_factory=list)   # list[Element]
    title: str = ""
    raw_bytes: int = 0
    duplicates_removed: int = 0
    hidden_skipped: int = 0

    def render(self) -> str:
        lines = []
        if self.title:
            lines.append(f"# {_truncate(self.title, 120)}")
        lines.extend(el.render() for el in self.elements)
        return "\n".join(lines)

    def by_ref(self, ref: str):
        for el in self.elements:
            if el.ref == ref:
                return el
        return None

    def find_by_text(self, text: str) -> list:
        """Exact label match first, then substring. Case-insensitive."""
        needle = _norm(text).lower()
        exact = [el for el in self.elements if el.label().lower() == needle]
        if exact:
            return exact
        return [el for el in self.elements if needle in el.label().lower()]

    def stats(self) -> dict:
        rendered = self.render()
        snap_bytes = len(rendered.encode("utf-8"))
        raw = self.raw_bytes
        saved = raw - snap_bytes
        return {
            "raw_bytes": raw,
            "snapshot_bytes": snap_bytes,
            "snapshot_chars": len(rendered),
            "compression_pct": round(100.0 * saved / raw, 2) if raw else 0.0,
            "size_ratio": round(raw / snap_bytes, 2) if snap_bytes else 0.0,
            "est_tokens_raw": math.ceil(raw / 4),
            "est_tokens_snapshot": math.ceil(len(rendered) / 4),
            "elements": len(self.elements),
            "duplicates_removed": self.duplicates_removed,
            "hidden_skipped": self.hidden_skipped,
        }

    def to_dict(self) -> dict:
        return {"title": self.title, "stats": self.stats(),
                "elements": [el.to_dict() for el in self.elements]}


# --------------------------------------------------------------------------
# Parser
# --------------------------------------------------------------------------

class _SnapshotParser(HTMLParser):
    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.title_parts: list = []
        self._in_title = False
        self._skip_depth = 0
        # stack of open kept elements: dicts collecting descendant text
        self._stack: list = []
        self.found: list = []          # finished element dicts, document order
        self._tag_counts: dict = {}
        self.hidden_skipped = 0

    # -- helpers ---------------------------------------------------------
    @staticmethod
    def _is_hidden(tag: str, attrs: dict) -> bool:
        if "hidden" in attrs:
            return True
        if (attrs.get("aria-hidden") or "").lower() == "true":
            return True
        if tag == "input" and (attrs.get("type") or "").lower() == "hidden":
            return True
        style = re.sub(r"\s+", "", (attrs.get("style") or "").lower())
        return "display:none" in style or "visibility:hidden" in style

    def _finish(self, node: dict) -> None:
        node["text"] = _truncate(" ".join(node.pop("text_parts")))
        self.found.append(node)

    # -- HTMLParser hooks --------------------------------------------------
    def handle_starttag(self, tag, attrs_list):
        attrs = {k.lower(): (v if v is not None else "") for k, v in attrs_list}
        if tag == "title":
            self._in_title = True
            return
        if tag in SKIP_CONTENT_TAGS:
            self._skip_depth += 1
            return
        if self._skip_depth:
            return
        if tag not in KEPT_TAGS:
            return
        if self._is_hidden(tag, attrs):
            self.hidden_skipped += 1
            return
        self._tag_counts[tag] = self._tag_counts.get(tag, 0) + 1
        node = {
            "tag": tag,
            "attrs": {k: _norm(attrs[k]) for k in KEPT_ATTRS if attrs.get(k)},
            "text_parts": [],
            "nth_of_type": self._tag_counts[tag],
            "order": len(self.found) + len(self._stack),
        }
        # inputs commonly carry their label in value= for submit/button types
        if tag == "input" and attrs.get("value") and \
                (attrs.get("type") or "").lower() in ("submit", "button", "reset"):
            node["text_parts"].append(attrs["value"])
        if tag in VOID_TAGS:
            self._finish(node)
        else:
            self._stack.append(node)

    def handle_startendtag(self, tag, attrs_list):
        self.handle_starttag(tag, attrs_list)
        if tag not in VOID_TAGS and tag in KEPT_TAGS and self._stack \
                and self._stack[-1]["tag"] == tag:
            self._finish(self._stack.pop())

    def handle_endtag(self, tag):
        if tag == "title":
            self._in_title = False
            return
        if tag in SKIP_CONTENT_TAGS:
            self._skip_depth = max(0, self._skip_depth - 1)
            return
        # close the nearest matching open kept element (tolerates bad nesting)
        for i in range(len(self._stack) - 1, -1, -1):
            if self._stack[i]["tag"] == tag:
                while len(self._stack) > i:
                    self._finish(self._stack.pop())
                return

    def handle_data(self, data):
        if self._in_title:
            self.title_parts.append(data)
            return
        if self._skip_depth or not data.strip():
            return
        for node in self._stack:      # descendant text labels its ancestors
            node["text_parts"].append(data)

    def close(self):
        super().close()
        while self._stack:            # unclosed tags still yield elements
            self._finish(self._stack.pop())


def _selector_for(node: dict) -> str:
    tag, attrs = node["tag"], node["attrs"]
    if attrs.get("id"):
        return f"#{attrs['id']}"
    if attrs.get("name"):
        return f'{tag}[name="{_css_escape(attrs["name"])}"]'
    if tag == "a" and attrs.get("href") and len(attrs["href"]) <= 80:
        return f'a[href="{_css_escape(attrs["href"])}"]'
    return f"{tag}:nth-of-type({node['nth_of_type']})"


def _signature_for(tag: str, text: str, attrs: dict) -> str:
    basis = "|".join([tag, text.lower()]
                     + [f"{k}={attrs[k]}" for k in sorted(attrs)])
    return hashlib.sha256(basis.encode("utf-8")).hexdigest()[:16]


def parse_html(html, max_elements: int = None) -> Snapshot:
    """Parse HTML (str or bytes) into a compact indexed Snapshot.

    max_elements caps the snapshot (document order) for very dense pages;
    stats still report the full raw size, so compression stays honest.
    """
    if isinstance(html, bytes):
        raw_bytes = len(html)
        html = html.decode("utf-8", errors="replace")
    else:
        raw_bytes = len(html.encode("utf-8"))
    parser = _SnapshotParser()
    parser.feed(html)
    parser.close()

    nodes = sorted(parser.found, key=lambda n: n["order"])
    snap = Snapshot(title=_norm(" ".join(parser.title_parts)),
                    raw_bytes=raw_bytes,
                    hidden_skipped=parser.hidden_skipped)
    seen = set()
    for node in nodes:
        attrs = node["attrs"]
        dedupe_key = (node["tag"], node["text"].lower(),
                      attrs.get("href", ""), attrs.get("name", ""),
                      attrs.get("type", ""), attrs.get("placeholder", ""),
                      attrs.get("aria-label", ""), attrs.get("id", ""))
        if dedupe_key in seen:
            snap.duplicates_removed += 1
            continue
        seen.add(dedupe_key)
        el = Element(
            ref=f"@e{len(snap.elements) + 1}",
            tag=node["tag"],
            text=node["text"],
            attrs=attrs,
            selector=_selector_for(node),
        )
        el.signature = _signature_for(el.tag, el.text, el.attrs)
        snap.elements.append(el)
        if max_elements and len(snap.elements) >= max_elements:
            break
    return snap


# --------------------------------------------------------------------------
# Selector cache
# --------------------------------------------------------------------------

class SelectorCache:
    """JSON cache: signature -> {ref, selector, tag, text, seen}.

    Refs (@e7) are per-snapshot and can renumber; signatures survive that.
    A signature hit means "same element as before, reuse its selector";
    a miss means new/changed — never trust the old ref blindly.
    """

    def __init__(self, path=None):
        self.path = Path(path) if path else None
        self.entries: dict = {}
        if self.path and self.path.exists():
            try:
                data = json.loads(self.path.read_text(encoding="utf-8"))
                if isinstance(data, dict):
                    self.entries = data.get("entries", {}) or {}
            except (ValueError, OSError):
                self.entries = {}      # corrupt cache = empty cache

    def save(self) -> None:
        if not self.path:
            return
        self.path.parent.mkdir(parents=True, exist_ok=True)
        tmp = self.path.with_suffix(self.path.suffix + ".tmp")
        tmp.write_text(json.dumps({"version": 1, "entries": self.entries},
                                  indent=2, ensure_ascii=False),
                       encoding="utf-8")
        os.replace(tmp, self.path)     # atomic: no half-written cache

    def remember(self, snapshot: Snapshot, save: bool = True) -> int:
        for el in snapshot.elements:
            prev = self.entries.get(el.signature, {})
            self.entries[el.signature] = {
                "ref": el.ref, "selector": el.selector, "tag": el.tag,
                "text": el.label(), "seen": int(prev.get("seen", 0)) + 1,
            }
        if save:
            self.save()
        return len(snapshot.elements)

    def lookup_signature(self, signature: str):
        return self.entries.get(signature)

    def lookup_ref(self, ref: str):
        for sig, entry in self.entries.items():
            if entry.get("ref") == ref:
                return {"signature": sig, **entry}
        return None

    def invalidate(self, ref: str = None, signature: str = None,
                   save: bool = True) -> bool:
        key = signature
        if key is None and ref is not None:
            hit = self.lookup_ref(ref)
            key = hit["signature"] if hit else None
        if key and key in self.entries:
            del self.entries[key]
            if save:
                self.save()
            return True
        return False

    def resolve(self, snapshot: Snapshot) -> dict:
        """Which snapshot elements are already known (reuse) vs new/changed."""
        hits, misses = [], []
        for el in snapshot.elements:
            entry = self.entries.get(el.signature)
            if entry and entry.get("selector") == el.selector:
                hits.append(el.ref)
            else:
                misses.append(el.ref)
        return {"hits": hits, "misses": misses,
                "hit_rate_pct": round(100.0 * len(hits)
                                      / max(1, len(snapshot.elements)), 2)}


# --------------------------------------------------------------------------
# Safety gate + action-plan batching
# --------------------------------------------------------------------------

class SafetyError(ValueError):
    """Raised when an intent touches payment/signing/credentials/secrets."""


ALLOWED_ACTIONS = {"click", "fill", "wait", "extract"}

# (pattern, reason). Word-boundary aware; "sign in" navigation is NOT blocked,
# signing a transaction/message is.
_DANGER = [
    (r"\b(pay|payment|checkout|purchase|buy now|place order|transfer|"
     r"send money|card number|credit card|debit card|cvv|cvc)\b", "payment"),
    (r"\b(sign transaction|sign message|signing|signature|"
     r"approve transaction|confirm transaction)\b", "signing"),
    (r"\b(password|passcode|credential|seed phrase|mnemonic|"
     r"private key|secret key|recovery phrase|otp|2fa|"
     r"verification code|one[- ]time code)\b", "credential/secret"),
]
_DANGER_RES = [(re.compile(p, re.IGNORECASE), why) for p, why in _DANGER]


def check_safety(*texts, field_type: str = "") -> None:
    """Raise SafetyError if any text (or a password field) is dangerous."""
    if (field_type or "").lower() == "password":
        raise SafetyError("blocked: password field — credentials are "
                          "typed by the human, never by a plan")
    for text in texts:
        if not text:
            continue
        for pattern, why in _DANGER_RES:
            m = pattern.search(str(text))
            if m:
                raise SafetyError(
                    f"blocked: {why} action ({m.group(0)!r} in {text!r}) — "
                    f"payment/signing/credential steps are human-only")


def _resolve_target(intent: dict, snapshot: Snapshot) -> Element:
    ref, text = intent.get("ref"), intent.get("text")
    if ref:
        el = snapshot.by_ref(ref) if snapshot else None
        if snapshot is not None and el is None:
            raise ValueError(f"unknown ref {ref!r} in snapshot")
        return el
    if text:
        if snapshot is None:
            raise ValueError("text target needs a snapshot to resolve against")
        matches = snapshot.find_by_text(text)
        if not matches:
            raise ValueError(f"no element matches text {text!r}")
        if len(matches) > 1:
            refs = ", ".join(m.ref for m in matches)
            raise ValueError(f"ambiguous text {text!r} matches {refs}; "
                             f"use a ref")
        return matches[0]
    raise ValueError("intent needs a 'ref' or 'text' target")


def build_plan(intents: list, snapshot: Snapshot = None) -> dict:
    """Validate intents and batch them into one plan.

    Intents: {"action": "click"|"fill"|"wait"|"extract",
              "ref": "@e7"} or {"action": ..., "text": "Search"},
              fill needs "value"; wait needs "ms" (or "stable_ms").
    Consecutive extract/wait steps share a batch (no page mutation between
    them); click/fill are barriers. Any invalid or dangerous step fails the
    whole plan — nothing partial is emitted.
    """
    if not isinstance(intents, list) or not intents:
        raise ValueError("intents must be a non-empty list")
    steps, batch = [], 0
    prev_mutating = True
    for i, intent in enumerate(intents):
        if not isinstance(intent, dict):
            raise ValueError(f"intent {i} is not an object")
        action = str(intent.get("action", "")).lower()
        if action not in ALLOWED_ACTIONS:
            raise ValueError(f"intent {i}: action {action!r} not allowed "
                             f"(allowed: {sorted(ALLOWED_ACTIONS)})")
        step = {"step": i + 1, "action": action}
        if action == "wait":
            ms = intent.get("ms", intent.get("stable_ms"))
            if ms is None or not isinstance(ms, (int, float)) or ms < 0:
                raise ValueError(f"intent {i}: wait needs non-negative 'ms'")
            step["ms"] = ms
            step["mode"] = "stable" if "stable_ms" in intent else "fixed"
        else:
            el = _resolve_target(intent, snapshot)
            if el is not None:
                step.update(ref=el.ref, tag=el.tag, label=el.label(),
                            selector=el.selector, signature=el.signature)
                check_safety(el.label(), el.attrs.get("name", ""),
                             el.attrs.get("placeholder", ""),
                             el.attrs.get("aria-label", ""),
                             field_type=el.attrs.get("type", ""))
            else:  # ref-only, no snapshot: still gate on the ref text given
                step["ref"] = intent["ref"]
            check_safety(intent.get("text", ""), intent.get("label", ""))
            if action == "fill":
                if "value" not in intent:
                    raise ValueError(f"intent {i}: fill needs a 'value'")
                step["value"] = intent["value"]
        mutating = action in ("click", "fill")
        if mutating or prev_mutating:
            batch += 1
        step["batch"] = batch
        prev_mutating = mutating
        steps.append(step)
    return {
        "version": 1,
        "steps": steps,
        "summary": {
            "actions": len(steps),
            "batches": batch,
            "naive_round_trips": len(steps),
            "batched_round_trips": 1,
            "round_trips_saved": len(steps) - 1,
        },
    }


# --------------------------------------------------------------------------
# Wait-for-stable (pure, testable)
# --------------------------------------------------------------------------

def wait_for_stable(mutation_timestamps, now: float,
                    quiet_ms: float = 300, timeout_ms: float = 10000) -> dict:
    """Decide if a page has stopped mutating.

    mutation_timestamps / now: millisecond timestamps (same clock).
    Stable once the last mutation is at least quiet_ms in the past.
    Returns {stable, wait_ms, timed_out}: poll again after wait_ms.
    """
    if quiet_ms < 0 or timeout_ms < 0:
        raise ValueError("quiet_ms/timeout_ms must be non-negative")
    stamps = sorted(float(t) for t in mutation_timestamps)
    if not stamps:
        return {"stable": True, "wait_ms": 0, "timed_out": False}
    since_last = now - stamps[-1]
    if since_last >= quiet_ms:
        return {"stable": True, "wait_ms": 0, "timed_out": False}
    waited = now - stamps[0]
    if waited >= timeout_ms:
        return {"stable": False, "wait_ms": 0, "timed_out": True}
    return {"stable": False,
            "wait_ms": min(quiet_ms - since_last, timeout_ms - waited),
            "timed_out": False}


# --------------------------------------------------------------------------
# Benchmark
# --------------------------------------------------------------------------

def benchmark_file(path, repeats: int = 20) -> dict:
    data = Path(path).read_bytes()
    times_ms, snap = [], None
    for _ in range(max(1, repeats)):
        start = time.perf_counter()
        snap = parse_html(data)
        times_ms.append((time.perf_counter() - start) * 1000)
    result = {"file": str(path), "repeats": max(1, repeats),
              "parse_ms_median": round(statistics.median(times_ms), 3),
              "parse_ms_min": round(min(times_ms), 3),
              "parse_ms_mean": round(statistics.mean(times_ms), 3)}
    result.update(snap.stats())
    return result


# --------------------------------------------------------------------------
# CLI
# --------------------------------------------------------------------------

def main(argv=None) -> int:
    ap = argparse.ArgumentParser(prog="fastnav", description=__doc__)
    sub = ap.add_subparsers(dest="cmd", required=True)

    p = sub.add_parser("snapshot", help="print compact element snapshot")
    p.add_argument("html_file")
    p.add_argument("--json", action="store_true")
    p.add_argument("--cache", help="also remember selectors in this JSON file")
    p.add_argument("--limit", type=int, help="cap snapshot at N elements")

    p = sub.add_parser("stats", help="raw vs snapshot size/token stats")
    p.add_argument("html_file")

    p = sub.add_parser("plan", help="build a validated batched plan")
    p.add_argument("html_file")
    p.add_argument("intents_json", help='JSON list, or "-" for stdin')

    p = sub.add_parser("benchmark", help="parse-time + size benchmark")
    p.add_argument("html_files", nargs="+")
    p.add_argument("--repeat", type=int, default=20)

    args = ap.parse_args(argv)
    try:
        if args.cmd == "snapshot":
            snap = parse_html(Path(args.html_file).read_bytes(),
                              max_elements=args.limit)
            if args.cache:
                cache = SelectorCache(args.cache)
                print(f"# cache: {cache.resolve(snap)}", file=sys.stderr)
                cache.remember(snap)
            print(json.dumps(snap.to_dict(), indent=2, ensure_ascii=False)
                  if args.json else snap.render())
        elif args.cmd == "stats":
            snap = parse_html(Path(args.html_file).read_bytes())
            print(json.dumps(snap.stats(), indent=2))
        elif args.cmd == "plan":
            snap = parse_html(Path(args.html_file).read_bytes())
            raw = sys.stdin.read() if args.intents_json == "-" \
                else Path(args.intents_json).read_text(encoding="utf-8")
            print(json.dumps(build_plan(json.loads(raw), snap),
                             indent=2, ensure_ascii=False))
        elif args.cmd == "benchmark":
            for f in args.html_files:
                r = benchmark_file(f, repeats=args.repeat)
                print(f"{r['file']}: raw={r['raw_bytes']}B "
                      f"snapshot={r['snapshot_bytes']}B "
                      f"({r['compression_pct']}% smaller, "
                      f"{r['size_ratio']}x) elements={r['elements']} "
                      f"dupes_removed={r['duplicates_removed']} "
                      f"parse_median={r['parse_ms_median']}ms "
                      f"tokens~{r['est_tokens_raw']}->{r['est_tokens_snapshot']}")
    except (ValueError, OSError) as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

# --------------------------------------------------------------------------
# v2: inspo from Skyvern / Stagehand / browser-use / Playwright MCP
# - Playwright MCP browser_find: return only matches, not whole snapshot
# - browser-use previous_cached_state + "*" new elements: snapshot diff
# - Stagehand observe(): scored candidates before acting, no execution
# - Skyvern code-caching + Stagehand ActCache: record plan, replay
#   deterministically (no model), self-heal = invalidate on signature drift
# - agent-browser interactive-only / compact render: fewer tokens per look
# --------------------------------------------------------------------------

def render_compact(snapshot) -> str:
    """Shorter render: '@e1 a Home /' — drops brackets/quotes/attr names."""
    lines = []
    for el in snapshot.elements:
        label = _truncate(el.label(), 60)
        extra = el.attrs.get("href") or el.attrs.get("name") or el.attrs.get("type") or ""
        if extra and extra != label:
            extra = _truncate(extra, 60)
            lines.append(f"{el.ref} {el.tag} {label} {extra}".rstrip())
        else:
            lines.append(f"{el.ref} {el.tag} {label}".rstrip())
    return "\n".join(lines)

def find_elements(snapshot, query, regex=False, limit=20):
    """Playwright-MCP-style find: only matching elements (+refs)."""
    if regex:
        pat = re.compile(query, re.IGNORECASE)
        hits = [el for el in snapshot.elements
                if pat.search(el.label()) or pat.search(el.attrs.get("href",""))]
    else:
        q = _norm(query).lower()
        hits = [el for el in snapshot.elements
                if q in el.label().lower() or q in el.attrs.get("href","").lower()
                or q in el.attrs.get("name","").lower()]
    return hits[:limit]

def render_find(snapshot, query, regex=False, limit=20) -> str:
    hits = find_elements(snapshot, query, regex=regex, limit=limit)
    return "\n".join(el.render() for el in hits) if hits else "(no matches)"

def diff_snapshots(old, new) -> dict:
    """browser-use-style diff: only what changed since last look."""
    old_sigs = {el.signature: el for el in old.elements}
    new_sigs = {el.signature: el for el in new.elements}
    added = [el for s, el in new_sigs.items() if s not in old_sigs]
    removed = [el for s, el in old_sigs.items() if s not in new_sigs]
    unchanged = len(set(old_sigs) & set(new_sigs))
    return {"added": added, "removed": removed, "unchanged": unchanged}

def render_diff(old, new) -> str:
    d = diff_snapshots(old, new)
    lines = [f"# diff: +{len(d['added'])} -{len(d['removed'])} ={d['unchanged']} unchanged"]
    lines += [f"* {el.render()}" for el in d["added"]]       # * = new (browser-use)
    lines += [f"- {el.ref} [{el.tag}] {_truncate(el.label(),60)!r}" for el in d["removed"]]
    return "\n".join(lines)

_VERB_TAGS = {"click": {"button","a","input"}, "fill": {"input","textarea","select"},
              "type": {"input","textarea"}, "select": {"select"},
              "open": {"a","button"}, "search": {"input","button","a"}}
_STOP = {"the","a","an","to","on","in","click","fill","type","press","open","select","button","link","field","please"}

def observe(snapshot, instruction, limit=5):
    """Stagehand observe(): ranked candidate actions, executes nothing.
    Selector-first: a high-confidence hit can act with no model call."""
    words = [w for w in re.findall(r"[a-z0-9]+", instruction.lower())]
    verb = next((w for w in words if w in _VERB_TAGS), None)
    terms = [w for w in words if w not in _STOP]
    scored = []
    for el in snapshot.elements:
        label = el.label().lower()
        if not label:
            continue
        score = 0.0
        if terms and " ".join(terms) in label:
            score += 5.0
        score += 2.0 * sum(1 for t in terms if t in label)
        if verb and el.tag in _VERB_TAGS[verb]:
            score += 1.0
        if el.tag in ("h1","h2","h3","h4","h5","h6","form"):
            score -= 2.0
        if score > 0:
            scored.append((score, el))
    scored.sort(key=lambda x: -x[0])
    return [{"score": s, "ref": el.ref, "tag": el.tag, "label": el.label(),
             "selector": el.selector, "signature": el.signature,
             "confident": bool(scored and s >= 5 and (len(scored) == 1 or s > scored[1][0]))}
            for s, el in scored[:limit]]

class ActionCache:
    """Skyvern code-caching / Stagehand ActCache, local JSON.
    Record a validated plan once; replay with zero model calls while every
    step signature still exists on the page. Drift -> invalidate (self-heal:
    caller re-observes / re-plans instead of clicking stale selectors)."""
    def __init__(self, path=None):
        self.path = Path(path) if path else None
        self.entries = {}
        if self.path and self.path.exists():
            try:
                data = json.loads(self.path.read_text(encoding="utf-8"))
                if isinstance(data, dict):
                    self.entries = data.get("entries", {}) or {}
            except (ValueError, OSError):
                self.entries = {}
    @staticmethod
    def _key(url, goal):
        return hashlib.sha256(f"{url}\n{_norm(goal).lower()}".encode()).hexdigest()[:24]
    def save(self):
        if not self.path:
            return
        self.path.parent.mkdir(parents=True, exist_ok=True)
        tmp = self.path.with_suffix(self.path.suffix + ".tmp")
        tmp.write_text(json.dumps({"version": 2, "entries": self.entries},
                                  indent=2, ensure_ascii=False), encoding="utf-8")
        os.replace(tmp, self.path)
    def record(self, url, goal, plan, save=True):
        # safety: never cache a plan the gate would refuse
        for step in plan.get("steps", []):
            check_safety(step.get("label",""))
        self.entries[self._key(url, goal)] = {
            "url": url, "goal": goal, "plan": plan,
            "signatures": [s["signature"] for s in plan["steps"] if s.get("signature")],
            "hits": 0}
        if save:
            self.save()
    def replay(self, url, goal, snapshot):
        """Return (plan, 'hit') or (None, reason). Invalidates on drift."""
        key = self._key(url, goal)
        entry = self.entries.get(key)
        if not entry:
            return None, "miss: no cached plan"
        live = {el.signature for el in snapshot.elements}
        missing = [s for s in entry["signatures"] if s not in live]
        if missing:
            del self.entries[key]
            self.save()
            return None, f"self-heal: {len(missing)} step signature(s) drifted, cache invalidated"
        entry["hits"] = int(entry.get("hits", 0)) + 1
        self.save()
        return entry["plan"], "hit: replay, 0 model calls"
