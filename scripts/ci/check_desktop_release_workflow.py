#!/usr/bin/env python3
"""Deterministic contract checker for .github/workflows/desktop-release.yml.

Uses only the Python 3 standard library (no PyYAML) to parse the workflow
structure, evaluate GitHub Actions job conditions including implicit success()
semantics over transitive DAG ancestors, and verify updater-manifest safety
under both normal and publish_only recovery runs.
"""
from __future__ import annotations

import argparse
from dataclasses import dataclass
from pathlib import Path
import re
import sys
from typing import Any


ROOT = Path(__file__).resolve().parents[2]
WORKFLOW_REL = Path(".github/workflows/desktop-release.yml")
DEFAULT_WORKFLOW = ROOT / WORKFLOW_REL

STATUS_FUNCTIONS = frozenset({"success", "failure", "cancelled", "always"})
SKIPPABLE_BUILD_JOBS = ("build-source", "release-draft", "build")
REQUIRED_JOBS = (
    "delivery-gate",
    "build-source",
    "release-draft",
    "build",
    "publish",
    "updater-manifest",
)

_BLOCK_SCALAR_RE = re.compile(r"^(?:&([A-Za-z0-9_-]+)\s+)?([|>])([+-])?$")
_KEY_VALUE_RE = re.compile(r"^([A-Za-z0-9_.-]+)\s*:(?:\s*(.*))?$")
_EXPR_TOKEN_RE = re.compile(
    r"\s*(?:(\|\||&&|==|!=|[()!])|'((?:''|[^'])*)'|([A-Za-z_][A-Za-z0-9_.-]*))"
)


class WorkflowParseError(ValueError):
    """Raised when the workflow YAML subset cannot be parsed deterministically."""


class ExpressionError(ValueError):
    """Raised when a GitHub Actions if-expression is malformed or unsupported."""


def _strip_inline_comment(raw: str) -> str:
    """Strip an unquoted YAML inline comment while preserving quoted text."""
    in_single = False
    in_double = False
    escaped = False
    for index, ch in enumerate(raw):
        if in_double:
            if escaped:
                escaped = False
            elif ch == "\\":
                escaped = True
            elif ch == '"':
                in_double = False
        elif in_single:
            if ch == "'":
                in_single = False
        else:
            if ch == '"':
                in_double = True
            elif ch == "'":
                in_single = True
            elif ch == "#" and (index == 0 or raw[index - 1].isspace()):
                return raw[:index].rstrip()
    return raw.rstrip()


def _unquote_scalar(raw: str) -> str:
    """Decode a YAML scalar to a plain string (matching yaml.BaseLoader)."""
    text = raw.strip()
    if len(text) >= 2 and text[0] == "'" and text[-1] == "'":
        return text[1:-1].replace("''", "'")
    if len(text) >= 2 and text[0] == '"' and text[-1] == '"':
        inner = text[1:-1]
        out: list[str] = []
        idx = 0
        while idx < len(inner):
            ch = inner[idx]
            if ch == "\\" and idx + 1 < len(inner):
                nxt = inner[idx + 1]
                escapes = {"n": "\n", "t": "\t", "r": "\r", '"': '"', "\\": "\\"}
                out.append(escapes.get(nxt, nxt))
                idx += 2
            else:
                out.append(ch)
                idx += 1
        return "".join(out)
    return text


def _parse_inline_list(raw: str) -> list[str]:
    """Parse a flat YAML flow sequence such as [a, b, c]."""
    inner = raw.strip()[1:-1].strip()
    if not inner:
        return []
    items: list[str] = []
    buf: list[str] = []
    in_single = False
    in_double = False
    escaped = False
    for ch in inner:
        if in_double:
            buf.append(ch)
            if escaped:
                escaped = False
            elif ch == "\\":
                escaped = True
            elif ch == '"':
                in_double = False
        elif in_single:
            buf.append(ch)
            if ch == "'":
                in_single = False
        else:
            if ch == '"':
                in_double = True
                buf.append(ch)
            elif ch == "'":
                in_single = True
                buf.append(ch)
            elif ch == ",":
                token = "".join(buf).strip()
                if token:
                    items.append(_unquote_scalar(token))
                buf = []
            else:
                buf.append(ch)
    tail = "".join(buf).strip()
    if tail:
        items.append(_unquote_scalar(tail))
    return items


def _next_significant(lines: list[str], idx: int) -> int:
    """Advance past blank and comment-only lines."""
    total = len(lines)
    while idx < total:
        stripped = lines[idx].strip()
        if stripped and not stripped.startswith("#"):
            return idx
        idx += 1
    return total


def _indent_of(line: str) -> int:
    return len(line) - len(line.lstrip(" "))


def _parse_block_scalar(
    lines: list[str],
    start_idx: int,
    parent_indent: int,
    style: str,
    chomp: str | None,
) -> tuple[str, int]:
    """Parse a literal (|) or folded (>) YAML block scalar."""
    collected: list[str] = []
    idx = start_idx
    total = len(lines)
    content_indent: int | None = None

    while idx < total:
        line = lines[idx]
        if not line.strip():
            collected.append("")
            idx += 1
            continue
        indent = _indent_of(line)
        if indent <= parent_indent:
            break
        if content_indent is None:
            content_indent = indent
        cut = min(content_indent, indent)
        collected.append(line[cut:])
        idx += 1

    trailing_blanks = 0
    while collected and collected[-1] == "":
        collected.pop()
        trailing_blanks += 1

    if style == "|":
        body = "\n".join(collected)
    else:
        paragraphs: list[str] = []
        current: list[str] = []
        for entry in collected:
            if entry == "":
                if current:
                    paragraphs.append(" ".join(current))
                    current = []
                paragraphs.append("")
            else:
                current.append(entry.strip())
        if current:
            paragraphs.append(" ".join(current))
        body = "\n".join(paragraphs)

    if chomp == "-":
        return body, idx
    if chomp == "+":
        return body + ("\n" * (trailing_blanks + (1 if collected else 0))), idx
    return (body + "\n") if collected else "", idx


def _parse_scalar_or_block(
    lines: list[str],
    idx: int,
    parent_indent: int,
    raw_value: str,
    anchors: dict[str, Any],
) -> tuple[Any, int]:
    """Parse a value that follows a mapping key or sequence dash."""
    cleaned = _strip_inline_comment(raw_value).strip()
    if not cleaned:
        nxt = _next_significant(lines, idx)
        if nxt >= len(lines) or _indent_of(lines[nxt]) <= parent_indent:
            return "", idx
        return _parse_node(lines, nxt, _indent_of(lines[nxt]), anchors)

    block_match = _BLOCK_SCALAR_RE.fullmatch(cleaned)
    if block_match:
        anchor_name, style, chomp = block_match.groups()
        text, nxt = _parse_block_scalar(lines, idx, parent_indent, style, chomp)
        if anchor_name:
            anchors[anchor_name] = text
        return text, nxt

    if cleaned.startswith("*"):
        alias = cleaned[1:].strip()
        return anchors.get(alias, cleaned), idx

    if cleaned.startswith("[") and cleaned.endswith("]"):
        return _parse_inline_list(cleaned), idx

    return _unquote_scalar(cleaned), idx


def _parse_sequence(
    lines: list[str],
    start_idx: int,
    base_indent: int,
    anchors: dict[str, Any],
) -> tuple[list[Any], int]:
    """Parse a YAML block sequence starting at base_indent."""
    items: list[Any] = []
    idx = start_idx
    total = len(lines)

    while True:
        idx = _next_significant(lines, idx)
        if idx >= total:
            break
        line = lines[idx]
        indent = _indent_of(line)
        if indent < base_indent:
            break
        if indent > base_indent:
            raise WorkflowParseError(
                f"line {idx + 1}: unexpected indentation in sequence"
            )
        content = line[indent:]
        if not (content == "-" or content.startswith("- ")):
            break

        rest = content[2:] if content.startswith("- ") else ""
        item_indent = indent + 2
        idx += 1

        if not _strip_inline_comment(rest).strip():
            nxt = _next_significant(lines, idx)
            if nxt >= total or _indent_of(lines[nxt]) <= indent:
                items.append("")
            else:
                val, idx = _parse_node(lines, nxt, _indent_of(lines[nxt]), anchors)
                items.append(val)
            continue

        kv_match = _KEY_VALUE_RE.match(rest)
        if kv_match and not rest.startswith(("'", '"', "[")):
            key, raw_val = kv_match.groups()
            mapping: dict[str, Any] = {}
            val, idx = _parse_scalar_or_block(
                lines, idx, item_indent, raw_val or "", anchors
            )
            mapping[key] = val
            nxt = _next_significant(lines, idx)
            if nxt < total and _indent_of(lines[nxt]) == item_indent:
                extra, idx = _parse_mapping(lines, nxt, item_indent, anchors)
                mapping.update(extra)
            items.append(mapping)
        else:
            val, idx = _parse_scalar_or_block(lines, idx, indent, rest, anchors)
            items.append(val)

    return items, idx


def _parse_mapping(
    lines: list[str],
    start_idx: int,
    base_indent: int,
    anchors: dict[str, Any],
) -> tuple[dict[str, Any], int]:
    """Parse a YAML block mapping starting at base_indent."""
    mapping: dict[str, Any] = {}
    idx = start_idx
    total = len(lines)

    while True:
        idx = _next_significant(lines, idx)
        if idx >= total:
            break
        line = lines[idx]
        indent = _indent_of(line)
        if indent < base_indent:
            break
        if indent > base_indent:
            raise WorkflowParseError(
                f"line {idx + 1}: unexpected indentation in mapping"
            )
        content = line[indent:]
        if content == "-" or content.startswith("- "):
            break
        kv_match = _KEY_VALUE_RE.match(content)
        if not kv_match:
            raise WorkflowParseError(f"line {idx + 1}: expected key: value mapping")
        key, raw_val = kv_match.groups()
        idx += 1
        val, idx = _parse_scalar_or_block(
            lines, idx, base_indent, raw_val or "", anchors
        )
        mapping[key] = val

    return mapping, idx


def _parse_node(
    lines: list[str],
    start_idx: int,
    base_indent: int,
    anchors: dict[str, Any],
) -> tuple[Any, int]:
    content = lines[start_idx][base_indent:]
    if content == "-" or content.startswith("- "):
        return _parse_sequence(lines, start_idx, base_indent, anchors)
    return _parse_mapping(lines, start_idx, base_indent, anchors)


def parse_workflow_yaml(text: str) -> dict[str, Any]:
    """Parse a GitHub Actions workflow YAML document using only stdlib."""
    lines = text.splitlines()
    anchors: dict[str, Any] = {}
    start = _next_significant(lines, 0)
    if start >= len(lines):
        raise WorkflowParseError("workflow document is empty")
    parsed, _ = _parse_mapping(lines, start, _indent_of(lines[start]), anchors)
    if not isinstance(parsed, dict):
        raise WorkflowParseError("workflow root must be a YAML mapping")
    return parsed


@dataclass(frozen=True)
class _ExprNode:
    kind: str
    value: Any = None
    left: _ExprNode | None = None
    right: _ExprNode | None = None


def strip_expression_wrapper(expr: str) -> str:
    """Strip an outer GitHub Actions ${{ ... }} wrapper when present."""
    text = expr.strip()
    if text.startswith("${{") and text.endswith("}}"):
        return text[3:-2].strip()
    return text


def _tokenize_expr(expr: str) -> list[tuple[str, str]]:
    tokens: list[tuple[str, str]] = []
    pos = 0
    length = len(expr)
    while pos < length:
        if expr[pos].isspace():
            pos += 1
            continue
        match = _EXPR_TOKEN_RE.match(expr, pos)
        if not match:
            raise ExpressionError(
                f"unexpected token near {expr[pos : pos + 20]!r} in expression"
            )
        op, string_lit, ident = match.groups()
        if op is not None:
            tokens.append(("OP", op))
        elif string_lit is not None:
            tokens.append(("STR", string_lit.replace("''", "'")))
        else:
            tokens.append(("IDENT", ident))
        pos = match.end()
    return tokens


class _ExprParser:
    def __init__(self, tokens: list[tuple[str, str]]) -> None:
        self.tokens = tokens
        self.pos = 0

    def peek(self) -> tuple[str, str] | None:
        if self.pos < len(self.tokens):
            return self.tokens[self.pos]
        return None

    def consume(self, expected_op: str | None = None) -> tuple[str, str]:
        tok = self.peek()
        if tok is None:
            raise ExpressionError("unexpected end of expression")
        if expected_op is not None and tok != ("OP", expected_op):
            raise ExpressionError(f"expected {expected_op!r}, got {tok[1]!r}")
        self.pos += 1
        return tok

    def parse(self) -> _ExprNode:
        node = self._parse_or()
        if self.peek() is not None:
            raise ExpressionError(f"trailing token {self.peek()[1]!r}")
        return node

    def _parse_or(self) -> _ExprNode:
        node = self._parse_and()
        while self.peek() == ("OP", "||"):
            self.consume("||")
            node = _ExprNode("or", left=node, right=self._parse_and())
        return node

    def _parse_and(self) -> _ExprNode:
        node = self._parse_not()
        while self.peek() == ("OP", "&&"):
            self.consume("&&")
            node = _ExprNode("and", left=node, right=self._parse_not())
        return node

    def _parse_not(self) -> _ExprNode:
        if self.peek() == ("OP", "!"):
            self.consume("!")
            return _ExprNode("not", left=self._parse_not())
        return self._parse_cmp()

    def _parse_cmp(self) -> _ExprNode:
        left = self._parse_primary()
        tok = self.peek()
        if tok in (("OP", "=="), ("OP", "!=")):
            _, op = self.consume()
            right = self._parse_primary()
            return _ExprNode(op, left=left, right=right)
        return left

    def _parse_primary(self) -> _ExprNode:
        tok = self.peek()
        if tok is None:
            raise ExpressionError("unexpected end of expression")
        kind, val = tok
        if kind == "OP" and val == "(":
            self.consume("(")
            node = self._parse_or()
            self.consume(")")
            return node
        if kind == "STR":
            self.consume()
            return _ExprNode("lit", value=val)
        if kind == "IDENT":
            self.consume()
            if self.peek() == ("OP", "("):
                self.consume("(")
                self.consume(")")
                if val not in STATUS_FUNCTIONS:
                    raise ExpressionError(f"unsupported function {val}()")
                return _ExprNode("func", value=val)
            if val == "true":
                return _ExprNode("lit", value=True)
            if val == "false":
                return _ExprNode("lit", value=False)
            return _ExprNode("path", value=val)
        raise ExpressionError(f"unexpected token {val!r}")


def parse_expression(expr: str) -> _ExprNode:
    """Parse a GitHub Actions conditional expression into an AST."""
    body = strip_expression_wrapper(expr)
    if not body:
        raise ExpressionError("empty expression")
    tokens = _tokenize_expr(body)
    return _ExprParser(tokens).parse()


def collect_status_functions(node: _ExprNode) -> set[str]:
    """Return all GitHub Actions status check functions referenced by node."""
    found: set[str] = set()
    if node.kind == "func":
        found.add(str(node.value))
    if node.left is not None:
        found.update(collect_status_functions(node.left))
    if node.right is not None:
        found.update(collect_status_functions(node.right))
    return found


def _eval_node(
    node: _ExprNode,
    *,
    event_name: str,
    inputs: dict[str, Any],
    needs_results: dict[str, str],
    ancestor_results: dict[str, str],
    workflow_cancelled: bool,
) -> Any:
    if node.kind == "lit":
        return node.value
    if node.kind == "func":
        fn = node.value
        if fn == "always":
            return True
        if fn == "cancelled":
            return bool(workflow_cancelled)
        if fn == "success":
            return (not workflow_cancelled) and all(
                res == "success" for res in ancestor_results.values()
            )
        if fn == "failure":
            return any(res == "failure" for res in ancestor_results.values())
        raise ExpressionError(f"unsupported function {fn}()")
    if node.kind == "path":
        path = str(node.value)
        if path == "github.event_name":
            return event_name
        if path.startswith("inputs."):
            return inputs.get(path.split(".", 1)[1], "")
        if path.startswith("github.event.inputs."):
            key = path[len("github.event.inputs.") :]
            val = inputs.get(key, "")
            return "true" if val is True else ("false" if val is False else val)
        parts = path.split(".")
        if len(parts) == 3 and parts[0] == "needs" and parts[2] == "result":
            return needs_results.get(parts[1], "")
        raise ExpressionError(f"unsupported context path {path!r}")
    if node.kind == "not":
        assert node.left is not None
        return not bool(
            _eval_node(
                node.left,
                event_name=event_name,
                inputs=inputs,
                needs_results=needs_results,
                ancestor_results=ancestor_results,
                workflow_cancelled=workflow_cancelled,
            )
        )
    if node.kind == "and":
        assert node.left is not None and node.right is not None
        left = _eval_node(
            node.left,
            event_name=event_name,
            inputs=inputs,
            needs_results=needs_results,
            ancestor_results=ancestor_results,
            workflow_cancelled=workflow_cancelled,
        )
        if not bool(left):
            return left
        return _eval_node(
            node.right,
            event_name=event_name,
            inputs=inputs,
            needs_results=needs_results,
            ancestor_results=ancestor_results,
            workflow_cancelled=workflow_cancelled,
        )
    if node.kind == "or":
        assert node.left is not None and node.right is not None
        left = _eval_node(
            node.left,
            event_name=event_name,
            inputs=inputs,
            needs_results=needs_results,
            ancestor_results=ancestor_results,
            workflow_cancelled=workflow_cancelled,
        )
        if bool(left):
            return left
        return _eval_node(
            node.right,
            event_name=event_name,
            inputs=inputs,
            needs_results=needs_results,
            ancestor_results=ancestor_results,
            workflow_cancelled=workflow_cancelled,
        )
    if node.kind in ("==", "!="):
        assert node.left is not None and node.right is not None
        left = _eval_node(
            node.left,
            event_name=event_name,
            inputs=inputs,
            needs_results=needs_results,
            ancestor_results=ancestor_results,
            workflow_cancelled=workflow_cancelled,
        )
        right = _eval_node(
            node.right,
            event_name=event_name,
            inputs=inputs,
            needs_results=needs_results,
            ancestor_results=ancestor_results,
            workflow_cancelled=workflow_cancelled,
        )
        eq = left == right
        return eq if node.kind == "==" else (not eq)
    raise ExpressionError(f"unknown AST node {node.kind!r}")


def evaluate_job_condition(
    expr: str | None,
    *,
    event_name: str,
    inputs: dict[str, Any],
    needs_results: dict[str, str],
    ancestor_results: dict[str, str],
    workflow_cancelled: bool = False,
) -> bool:
    """Evaluate a job-level if condition with GitHub Actions implicit success().

    Per GitHub Actions rules, if a job omits `if` or its `if` expression does
    not invoke a status check function (success, failure, cancelled, always),
    GitHub Actions implicitly wraps it with `success() && (<expr>)`. At job
    level, `success()` is true only when the workflow is not cancelled AND
    every transitive upstream ancestor job in the needs graph succeeded.
    """
    implicit_success = (not workflow_cancelled) and all(
        res == "success" for res in ancestor_results.values()
    )
    if expr is None or not expr.strip():
        return implicit_success

    ast = parse_expression(expr)
    status_fns = collect_status_functions(ast)
    evaluated = bool(
        _eval_node(
            ast,
            event_name=event_name,
            inputs=inputs,
            needs_results=needs_results,
            ancestor_results=ancestor_results,
            workflow_cancelled=workflow_cancelled,
        )
    )
    if not status_fns:
        return implicit_success and evaluated
    return evaluated


def normalize_needs(raw_needs: Any) -> list[str]:
    """Normalize a job's needs field into a list of job IDs."""
    if raw_needs is None or raw_needs == "":
        return []
    if isinstance(raw_needs, str):
        return [raw_needs]
    if isinstance(raw_needs, list):
        return [str(item) for item in raw_needs]
    raise WorkflowParseError(f"unsupported needs format: {raw_needs!r}")


def _topological_order(jobs: dict[str, dict[str, Any]]) -> list[str]:
    order: list[str] = []
    visiting: set[str] = set()
    visited: set[str] = set()

    def visit(job_id: str) -> None:
        if job_id in visited:
            return
        if job_id in visiting:
            raise WorkflowParseError(f"cycle detected in job needs at {job_id!r}")
        visiting.add(job_id)
        job = jobs.get(job_id)
        if not isinstance(job, dict):
            raise WorkflowParseError(f"unknown job referenced in needs: {job_id!r}")
        for dep in normalize_needs(job.get("needs")):
            if dep not in jobs:
                raise WorkflowParseError(
                    f"job {job_id!r} needs unknown job {dep!r}"
                )
            visit(dep)
        visiting.remove(job_id)
        visited.add(job_id)
        order.append(job_id)

    for name in jobs:
        visit(name)
    return order


def _transitive_ancestors(
    jobs: dict[str, dict[str, Any]], job_id: str
) -> set[str]:
    ancestors: set[str] = set()
    stack = list(normalize_needs(jobs[job_id].get("needs")))
    while stack:
        dep = stack.pop()
        if dep not in ancestors:
            ancestors.add(dep)
            stack.extend(normalize_needs(jobs[dep].get("needs")))
    return ancestors


def simulate_workflow_dag(
    jobs: dict[str, dict[str, Any]],
    *,
    event_name: str = "workflow_dispatch",
    publish_only: bool = False,
    outcomes: dict[str, str] | None = None,
    cancel_before: str | None = None,
) -> dict[str, str]:
    """Simulate GitHub Actions job scheduling across the full job DAG."""
    outcomes = outcomes or {}
    order = _topological_order(jobs)
    results: dict[str, str] = {}
    workflow_cancelled = False
    inputs = {"publish_only": publish_only}

    for job_id in order:
        if cancel_before == job_id:
            workflow_cancelled = True
        job = jobs[job_id]
        direct_needs = normalize_needs(job.get("needs"))
        ancestors = _transitive_ancestors(jobs, job_id)
        needs_results = {dep: results[dep] for dep in direct_needs}
        ancestor_results = {dep: results[dep] for dep in ancestors}

        should_run = evaluate_job_condition(
            job.get("if"),
            event_name=event_name,
            inputs=inputs,
            needs_results=needs_results,
            ancestor_results=ancestor_results,
            workflow_cancelled=workflow_cancelled,
        )
        if not should_run:
            results[job_id] = "skipped"
        else:
            outcome = outcomes.get(job_id, "success")
            results[job_id] = outcome
            if outcome == "cancelled":
                workflow_cancelled = True

    return results


def _iter_strings(obj: Any):
    if isinstance(obj, str):
        yield obj
    elif isinstance(obj, list):
        for item in obj:
            yield from _iter_strings(item)
    elif isinstance(obj, dict):
        for val in obj.values():
            yield from _iter_strings(val)


def check_workflow_text(text: str) -> list[str]:
    """Run all deterministic static and DAG contract checks on workflow text."""
    errors: list[str] = []
    try:
        workflow = parse_workflow_yaml(text)
    except WorkflowParseError as exc:
        return [f"YAML parse error: {exc}"]

    # 1. Verify workflow_dispatch recovery inputs.
    on_block = workflow.get("on")
    if not isinstance(on_block, dict):
        errors.append("missing top-level 'on' mapping")
        return errors
    dispatch = on_block.get("workflow_dispatch")
    inputs = dispatch.get("inputs") if isinstance(dispatch, dict) else None
    if not isinstance(inputs, dict):
        errors.append("missing on.workflow_dispatch.inputs mapping")
    else:
        tag_input = inputs.get("tag")
        pub_only = inputs.get("publish_only")
        src_run = inputs.get("source_run_id")
        if not isinstance(tag_input, dict) or tag_input.get("required") != "true":
            errors.append("workflow_dispatch.inputs.tag must be required: true")
        if not isinstance(pub_only, dict) or pub_only.get("type") != "boolean" or pub_only.get("default") != "false":
            errors.append(
                "workflow_dispatch.inputs.publish_only must be boolean with default false"
            )
        if not isinstance(src_run, dict) or src_run.get("type") != "string" or src_run.get("default") != "":
            errors.append(
                "workflow_dispatch.inputs.source_run_id must be string with default ''"
            )

    # 2. Verify required job topology.
    jobs = workflow.get("jobs")
    if not isinstance(jobs, dict):
        errors.append("missing top-level 'jobs' mapping")
        return errors

    missing_jobs = [name for name in REQUIRED_JOBS if name not in jobs]
    if missing_jobs:
        errors.append(f"missing required jobs: {', '.join(missing_jobs)}")
        return errors

    publish_job = jobs["publish"]
    updater_job = jobs["updater-manifest"]

    publish_needs = set(normalize_needs(publish_job.get("needs")))
    expected_publish_needs = {"delivery-gate", "build", "build-source", "release-draft"}
    if publish_needs != expected_publish_needs:
        errors.append(
            f"publish.needs mismatch: expected {sorted(expected_publish_needs)}, got {sorted(publish_needs)}"
        )

    updater_needs = normalize_needs(updater_job.get("needs"))
    if updater_needs != ["publish"]:
        errors.append(
            f"updater-manifest.needs must be ['publish'], got {updater_needs!r}"
        )

    # 3. Verify updater-manifest if-expression static safety (no implicit success()).
    updater_if = updater_job.get("if")
    if not isinstance(updater_if, str) or not updater_if.strip():
        errors.append(
            "updater-manifest must define an explicit if condition to avoid implicit success() skipping under publish_only"
        )
    else:
        try:
            ast = parse_expression(updater_if)
        except ExpressionError as exc:
            errors.append(f"updater-manifest.if expression error: {exc}")
        else:
            status_fns = collect_status_functions(ast)
            if not status_fns:
                errors.append(
                    "updater-manifest.if must invoke a status check function (such as !cancelled()) so GitHub Actions does not prepend implicit success()"
                )
            if "cancelled" not in status_fns:
                errors.append(
                    "updater-manifest.if must explicitly guard with !cancelled() to fail closed on workflow cancellation"
                )
            if "needs.publish.result" not in updater_if:
                errors.append(
                    "updater-manifest.if must explicitly require needs.publish.result == 'success'"
                )

    # 4. Run full deterministic DAG simulation matrix.
    matrix: list[tuple[str, dict[str, Any], str]] = [
        (
            "normal tag push all success",
            {"event_name": "push", "publish_only": False},
            "success",
        ),
        (
            "normal workflow_dispatch all success",
            {"event_name": "workflow_dispatch", "publish_only": False},
            "success",
        ),
        (
            "publish_only recovery with skipped build jobs",
            {"event_name": "workflow_dispatch", "publish_only": True},
            "success",
        ),
        (
            "normal mode publish failure",
            {
                "event_name": "push",
                "publish_only": False,
                "outcomes": {"publish": "failure"},
            },
            "skipped",
        ),
        (
            "publish_only mode publish failure",
            {
                "event_name": "workflow_dispatch",
                "publish_only": True,
                "outcomes": {"publish": "failure"},
            },
            "skipped",
        ),
        (
            "normal mode publish cancelled",
            {
                "event_name": "push",
                "publish_only": False,
                "outcomes": {"publish": "cancelled"},
            },
            "skipped",
        ),
        (
            "publish_only mode publish cancelled",
            {
                "event_name": "workflow_dispatch",
                "publish_only": True,
                "outcomes": {"publish": "cancelled"},
            },
            "skipped",
        ),
        (
            "normal mode build failure skips publish and updater-manifest",
            {
                "event_name": "push",
                "publish_only": False,
                "outcomes": {"build": "failure"},
            },
            "skipped",
        ),
        (
            "publish_only mode delivery-gate failure skips publish and updater-manifest",
            {
                "event_name": "workflow_dispatch",
                "publish_only": True,
                "outcomes": {"delivery-gate": "failure"},
            },
            "skipped",
        ),
        (
            "normal mode workflow cancelled immediately after publish success",
            {
                "event_name": "push",
                "publish_only": False,
                "cancel_before": "updater-manifest",
            },
            "skipped",
        ),
        (
            "publish_only mode workflow cancelled immediately after publish success",
            {
                "event_name": "workflow_dispatch",
                "publish_only": True,
                "cancel_before": "updater-manifest",
            },
            "skipped",
        ),
    ]

    for label, kwargs, expected_updater in matrix:
        try:
            sim = simulate_workflow_dag(jobs, **kwargs)
        except (WorkflowParseError, ExpressionError) as exc:
            errors.append(f"DAG simulation failed for '{label}': {exc}")
            continue
        actual = sim.get("updater-manifest")
        if actual != expected_updater:
            errors.append(
                f"DAG scenario '{label}': expected updater-manifest={expected_updater!r}, got {actual!r} (dag={sim})"
            )
        if kwargs.get("publish_only") and not kwargs.get("outcomes") and not kwargs.get("cancel_before"):
            for skipped_job in SKIPPABLE_BUILD_JOBS:
                if sim.get(skipped_job) != "skipped":
                    errors.append(
                        f"DAG scenario '{label}': expected {skipped_job}='skipped', got {sim.get(skipped_job)!r}"
                    )
            if sim.get("publish") != "success":
                errors.append(
                    f"DAG scenario '{label}': expected publish='success', got {sim.get('publish')!r}"
                )

    # 5. Ensure updater-manifest never references outputs of skipped/non-needed jobs.
    forbidden_output_re = re.compile(r"needs\.([A-Za-z0-9_-]+)\.outputs\.")
    for text_val in _iter_strings(updater_job):
        for match in forbidden_output_re.finditer(text_val):
            ref_job = match.group(1)
            if ref_job in SKIPPABLE_BUILD_JOBS or ref_job not in updater_needs:
                errors.append(
                    f"updater-manifest references outputs of skipped or non-needed job {ref_job!r}: {match.group(0)}"
                )

    # 6. Verify minimal permissions on updater-manifest.
    perms = updater_job.get("permissions")
    if perms != {"contents": "write"}:
        errors.append(
            f"updater-manifest.permissions must be {{'contents': 'write'}}, got {perms!r}"
        )

    # 7. Verify updater-manifest steps: no shell injection, fail-closed tag validation,
    #    latest.json integrity verification before upload, and latest-marker restoration.
    steps = updater_job.get("steps")
    if not isinstance(steps, list) or len(steps) < 2:
        errors.append("updater-manifest must define republish and restore-latest steps")
        return errors

    for idx, step in enumerate(steps):
        if not isinstance(step, dict):
            errors.append(f"updater-manifest.steps[{idx}] is not a mapping")
            continue
        step_name = step.get("name", f"step-{idx}")
        run_script = step.get("run", "")
        env_map = step.get("env")
        if run_script:
            if "${{" in run_script:
                errors.append(
                    f"updater-manifest step {step_name!r} interpolates GitHub Actions expression directly into run shell; pass via env instead"
                )
            if "set -euo pipefail" not in run_script:
                errors.append(
                    f"updater-manifest step {step_name!r} must enable 'set -euo pipefail'"
                )
            if '[[ "$RELEASE_TAG" =~ ^desktop-v[0-9]+\\.[0-9]+\\.[0-9]+$ ]]' not in run_script:
                errors.append(
                    f"updater-manifest step {step_name!r} must validate RELEASE_TAG format"
                )
            if not isinstance(env_map, dict):
                errors.append(f"updater-manifest step {step_name!r} missing env mapping")
            else:
                tag_expr = env_map.get("RELEASE_TAG", "")
                if tag_expr != "${{ github.event.inputs.tag || github.ref_name }}":
                    errors.append(
                        f"updater-manifest step {step_name!r} env.RELEASE_TAG must be '${{{{ github.event.inputs.tag || github.ref_name }}}}', got {tag_expr!r}"
                    )
                if env_map.get("GH_TOKEN") != "${{ secrets.GITHUB_TOKEN }}":
                    errors.append(
                        f"updater-manifest step {step_name!r} env.GH_TOKEN must be '${{{{ secrets.GITHUB_TOKEN }}}}'"
                    )

    republish = next(
        (
            s
            for s in steps
            if isinstance(s, dict)
            and s.get("name") == "Republish latest.json under the desktop-updater tag"
        ),
        None,
    )
    if republish is None:
        errors.append(
            "updater-manifest missing step 'Republish latest.json under the desktop-updater tag'"
        )
    else:
        run_script = republish.get("run", "")
        required_fragments = (
            'gh release download "$RELEASE_TAG" --repo "$GITHUB_REPOSITORY"',
            "--pattern latest.json --output latest.json",
            "jq -e",
            '("desktop-v" + .version) == $tag',
            ".platforms",
            "gh release create desktop-updater --repo \"$GITHUB_REPOSITORY\"",
            "--prerelease",
            'gh release upload desktop-updater latest.json --repo "$GITHUB_REPOSITORY" --clobber',
        )
        missing_frags = [frag for frag in required_fragments if frag not in run_script]
        if missing_frags:
            errors.append(
                f"updater-manifest republish step missing required guards: {missing_frags}"
            )
        else:
            dl_pos = run_script.index("gh release download")
            jq_pos = run_script.index("jq -e")
            upload_pos = run_script.index("gh release upload desktop-updater")
            if not (dl_pos < jq_pos < upload_pos):
                errors.append(
                    "updater-manifest must validate latest.json with jq -e AFTER download and BEFORE upload"
                )

    restore = next(
        (
            s
            for s in steps
            if isinstance(s, dict)
            and s.get("name") == 'Restore the CLI release as the repo\'s "Latest"'
        ),
        None,
    )
    if restore is None:
        errors.append(
            "updater-manifest missing step 'Restore the CLI release as the repo's \"Latest\"'"
        )
    else:
        restore_run = restore.get("run", "")
        for frag in (
            'CLI_TAG="${RELEASE_TAG#desktop-}"',
            'gh release edit "$CLI_TAG" --repo "$GITHUB_REPOSITORY" --latest',
            'gh release edit "$RELEASE_TAG" --repo "$GITHUB_REPOSITORY" --latest=false',
        ):
            if frag not in restore_run:
                errors.append(
                    f"updater-manifest restore-latest step missing required command: {frag}"
                )

    # 8. Preserve critical publish_only security guards in publish job.
    publish_steps = publish_job.get("steps")
    if not isinstance(publish_steps, list):
        errors.append("publish.steps missing or invalid")
    else:
        recovery_step = next(
            (s for s in publish_steps if isinstance(s, dict) and s.get("id") == "recovery"),
            None,
        )
        if recovery_step is None:
            errors.append("publish job missing 'recovery' step for publish_only")
        else:
            rec_run = recovery_step.get("run", "")
            for guard in (
                'WORKFLOW_REF" == refs/heads/main && "$REF_PROTECTED" == true',
                'SOURCE_RUN_ID" =~ ^[1-9][0-9]*$',
                "windows-desktop-receipt.json",
            ):
                if guard not in rec_run:
                    errors.append(
                        f"publish.recovery missing required security guard: {guard}"
                    )
        prepare_step = next(
            (
                s
                for s in publish_steps
                if isinstance(s, dict)
                and s.get("name") == "Prepare Linux installer readers"
            ),
            None,
        )
        if prepare_step is None or "sha256sum --check --strict" not in prepare_step.get("run", ""):
            errors.append("publish job missing pinned minisign SHA256 verification")

    return errors


def check_workflow_file(path: Path = DEFAULT_WORKFLOW) -> list[str]:
    """Read and validate a workflow file, catching I/O and encoding errors."""
    try:
        text = path.read_text(encoding="utf-8")
    except OSError as exc:
        return [f"cannot read workflow file {path}: {exc}"]
    except UnicodeDecodeError as exc:
        return [f"workflow file {path} is not valid UTF-8: {exc}"]
    return check_workflow_text(text)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Verify desktop-release.yml publish_only updater-manifest contract."
    )
    parser.add_argument(
        "workflow",
        nargs="?",
        type=Path,
        default=DEFAULT_WORKFLOW,
        help=f"Path to workflow YAML (default: {WORKFLOW_REL})",
    )
    args = parser.parse_args(argv)
    failures = check_workflow_file(args.workflow)
    if failures:
        for failure in failures:
            print(f"FAIL: {failure}", file=sys.stderr)
        return 1
    print(f"OK: {args.workflow} satisfies desktop-release updater-manifest contract")
    return 0


if __name__ == "__main__":
    sys.exit(main())
