#!/usr/bin/env python3
"""Deterministic contract checker for .github/workflows/desktop-release.yml.

Uses only the Python 3 standard library (no PyYAML) to parse the workflow
structure, evaluate GitHub Actions job conditions with official operator
precedence and implicit success() semantics over transitive DAG ancestors,
and verify updater-manifest safety under normal and publish_only recovery runs.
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
EXPECTED_UPDATER_STEP_NAMES = (
    "Republish latest.json under the desktop-updater tag",
    'Restore the CLI release as the repo\'s "Latest"',
)
ALLOWED_UPDATER_STEP_KEYS = frozenset({"name", "shell", "env", "run"})
ALLOWED_UPDATER_ENV_KEYS = frozenset({"GH_TOKEN", "RELEASE_TAG"})

_BLOCK_SCALAR_RE = re.compile(r"^(?:&([A-Za-z0-9_-]+)\s+)?([|>])([+-])?$")
_KEY_VALUE_RE = re.compile(r"^([A-Za-z0-9_.-]+)\s*:(?:\s*(.*))?$")
_EXPR_TOKEN_RE = re.compile(
    r"\s*(?:(\|\||&&|==|!=|[()!])|'((?:''|[^'])*)'|([A-Za-z_][A-Za-z0-9_.-]*))"
)
_NEEDS_OUTPUT_REF_RE = re.compile(
    r"""needs(?:\.([A-Za-z0-9_-]+)|\[['"]([A-Za-z0-9_-]+)['"]\])"""
    r"""(?:\.outputs\b|\[['"]outputs['"]\])"""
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


def _unquote_scalar(raw: str, line_no: int = 0) -> str:
    """Decode a YAML scalar to a plain string (matching yaml.BaseLoader)."""
    text = raw.strip()
    if not text:
        return ""
    if text[0] == "'":
        if len(text) < 2 or text[-1] != "'":
            raise WorkflowParseError(
                f"line {line_no}: unclosed single-quoted scalar"
            )
        inner = text[1:-1]
        out_s: list[str] = []
        idx = 0
        while idx < len(inner):
            if inner[idx] == "'":
                if idx + 1 < len(inner) and inner[idx + 1] == "'":
                    out_s.append("'")
                    idx += 2
                else:
                    raise WorkflowParseError(
                        f"line {line_no}: unescaped single quote in scalar"
                    )
            else:
                out_s.append(inner[idx])
                idx += 1
        return "".join(out_s)
    if text[0] == '"':
        if len(text) < 2 or text[-1] != '"':
            raise WorkflowParseError(
                f"line {line_no}: unclosed double-quoted scalar"
            )
        inner = text[1:-1]
        out_d: list[str] = []
        idx = 0
        while idx < len(inner):
            ch = inner[idx]
            if ch == '"':
                raise WorkflowParseError(
                    f"line {line_no}: unescaped double quote in scalar"
                )
            if ch == "\\":
                if idx + 1 >= len(inner):
                    raise WorkflowParseError(
                        f"line {line_no}: trailing backslash in double-quoted scalar"
                    )
                nxt = inner[idx + 1]
                simple = {
                    "n": "\n",
                    "t": "\t",
                    "r": "\r",
                    '"': '"',
                    "\\": "\\",
                    "/": "/",
                    "0": "\0",
                }
                if nxt in simple:
                    out_d.append(simple[nxt])
                    idx += 2
                elif nxt in ("x", "u", "U"):
                    width = {"x": 2, "u": 4, "U": 8}[nxt]
                    hex_part = inner[idx + 2 : idx + 2 + width]
                    if len(hex_part) != width or not re.fullmatch(
                        r"[0-9A-Fa-f]+", hex_part
                    ):
                        raise WorkflowParseError(
                            f"line {line_no}: invalid \\{nxt} escape in double-quoted scalar"
                        )
                    codepoint = int(hex_part, 16)
                    if codepoint > 0x10FFFF or 0xD800 <= codepoint <= 0xDFFF:
                        raise WorkflowParseError(
                            f"line {line_no}: out-of-range or surrogate Unicode escape \\{nxt}{hex_part}"
                        )
                    out_d.append(chr(codepoint))
                    idx += 2 + width
                else:
                    raise WorkflowParseError(
                        f"line {line_no}: unsupported escape \\{nxt} in double-quoted scalar"
                    )
            else:
                out_d.append(ch)
                idx += 1
        return "".join(out_d)
    if text.startswith("{"):
        raise WorkflowParseError(
            f"line {line_no}: unsupported inline flow mapping syntax"
        )
    return text


def _parse_inline_list(raw: str, line_no: int = 0) -> list[str]:
    """Parse a flat YAML flow sequence such as [a, b, c]."""
    stripped = raw.strip()
    if not (stripped.startswith("[") and stripped.endswith("]")):
        raise WorkflowParseError(f"line {line_no}: unclosed inline list")
    inner = stripped[1:-1].strip()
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
            elif ch in ("[", "{"):
                raise WorkflowParseError(
                    f"line {line_no}: nested flow collections are not supported"
                )
            elif ch == ",":
                token = "".join(buf).strip()
                if not token:
                    raise WorkflowParseError(
                        f"line {line_no}: empty element in inline list"
                    )
                items.append(_unquote_scalar(token, line_no))
                buf = []
            else:
                buf.append(ch)
    if in_single or in_double:
        raise WorkflowParseError(f"line {line_no}: unclosed quote inside inline list")
    tail = "".join(buf).strip()
    if tail:
        items.append(_unquote_scalar(tail, line_no))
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
    if "\t" in line[: len(line) - len(line.lstrip())]:
        raise WorkflowParseError("tab indentation is not supported in YAML")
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


def _reject_unexpected_continuation(
    lines: list[str], idx: int, parent_indent: int
) -> None:
    """Reject unsupported multi-line plain scalar continuations explicitly."""
    nxt = _next_significant(lines, idx)
    if nxt < len(lines) and _indent_of(lines[nxt]) > parent_indent:
        raise WorkflowParseError(
            f"line {nxt + 1}: unexpected indented continuation after inline scalar"
        )


def _parse_scalar_or_block(
    lines: list[str],
    idx: int,
    parent_indent: int,
    raw_value: str,
    anchors: dict[str, Any],
    line_no: int,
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
        if alias not in anchors:
            raise WorkflowParseError(
                f"line {line_no}: reference to undefined YAML alias *{alias}"
            )
        _reject_unexpected_continuation(lines, idx, parent_indent)
        return anchors[alias], idx

    if cleaned.startswith("["):
        val = _parse_inline_list(cleaned, line_no)
        _reject_unexpected_continuation(lines, idx, parent_indent)
        return val, idx

    val = _unquote_scalar(cleaned, line_no)
    _reject_unexpected_continuation(lines, idx, parent_indent)
    return val, idx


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

        line_no = idx + 1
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
        if kv_match and not rest.startswith(("'", '"', "[", "{")):
            key, raw_val = kv_match.groups()
            mapping: dict[str, Any] = {}
            val, idx = _parse_scalar_or_block(
                lines, idx, item_indent, raw_val or "", anchors, line_no
            )
            mapping[key] = val
            nxt = _next_significant(lines, idx)
            if nxt < total and _indent_of(lines[nxt]) == item_indent:
                extra, idx = _parse_mapping(lines, nxt, item_indent, anchors)
                for extra_key, extra_val in extra.items():
                    if extra_key in mapping:
                        raise WorkflowParseError(
                            f"line {line_no}: duplicate mapping key {extra_key!r} in sequence item"
                        )
                    mapping[extra_key] = extra_val
            items.append(mapping)
        else:
            val, idx = _parse_scalar_or_block(
                lines, idx, indent, rest, anchors, line_no
            )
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
        line_no = idx + 1
        key, raw_val = kv_match.groups()
        if key in mapping:
            raise WorkflowParseError(
                f"line {line_no}: duplicate mapping key {key!r}"
            )
        idx += 1
        val, idx = _parse_scalar_or_block(
            lines, idx, base_indent, raw_val or "", anchors, line_no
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
    root_indent = _indent_of(lines[start])
    if root_indent != 0:
        raise WorkflowParseError(
            f"line {start + 1}: root mapping must start at column 0"
        )
    parsed, next_idx = _parse_mapping(lines, start, root_indent, anchors)
    rem = _next_significant(lines, next_idx)
    if rem < len(lines):
        raise WorkflowParseError(
            f"line {rem + 1}: unconsumed trailing content in YAML document"
        )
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
    """Recursive-descent parser matching official GitHub Actions precedence.

    Precedence (lowest to highest):
      1. ||  (logical OR)
      2. &&  (logical AND)
      3. ==, != (equality / inequality)
      4. !   (logical NOT -- binds tighter than == / !=)
      5. primary (parentheses, status functions, literals, context paths)
    """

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
        node = self._parse_cmp()
        while self.peek() == ("OP", "&&"):
            self.consume("&&")
            node = _ExprNode("and", left=node, right=self._parse_cmp())
        return node

    def _parse_cmp(self) -> _ExprNode:
        left = self._parse_unary()
        tok = self.peek()
        if tok in (("OP", "=="), ("OP", "!=")):
            _, op = self.consume()
            right = self._parse_unary()
            if self.peek() in (("OP", "=="), ("OP", "!=")):
                raise ExpressionError("chained equality comparisons are not supported")
            return _ExprNode(op, left=left, right=right)
        return left

    def _parse_unary(self) -> _ExprNode:
        if self.peek() == ("OP", "!"):
            self.consume("!")
            return _ExprNode("not", left=self._parse_unary())
        return self._parse_primary()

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
            lowered = val.lower()
            if lowered == "true":
                return _ExprNode("lit", value=True)
            if lowered == "false":
                return _ExprNode("lit", value=False)
            if lowered == "null":
                return _ExprNode("lit", value=None)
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


def _compare_values(left: Any, right: Any) -> bool:
    """Compare GitHub Actions values (case-insensitive strings, reject all mixed types)."""
    if left is None and right is None:
        return True
    if left is None or right is None:
        raise ExpressionError(
            f"mixed-type comparison is not supported: {type(left).__name__} vs {type(right).__name__}"
        )
    if type(left) is not type(right):
        raise ExpressionError(
            f"mixed-type comparison is not supported: {type(left).__name__} vs {type(right).__name__}"
        )
    if isinstance(left, bool):
        return left == right
    if isinstance(left, str):
        return left.lower() == right.lower()
    raise ExpressionError(
        f"unsupported comparison operand type: {type(left).__name__}"
    )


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
            key = path.split(".", 1)[1]
            return inputs.get(key, None)
        if path.startswith("github.event.inputs."):
            key = path[len("github.event.inputs.") :]
            val = inputs.get(key, None)
            if val is None:
                return None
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
        eq = _compare_values(left, right)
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
    if expr is not None and not isinstance(expr, str):
        raise ExpressionError(
            f"job if condition must be a string, got {type(expr).__name__}"
        )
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
    if isinstance(raw_needs, list) and all(
        isinstance(item, str) and item.strip() for item in raw_needs
    ):
        return list(raw_needs)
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
    publish_only: bool | None = None,
    outcomes: dict[str, str] | None = None,
    cancel_before: str | None = None,
) -> dict[str, str]:
    """Simulate GitHub Actions job scheduling across the full job DAG.

    For `push` events, `inputs` stays empty unless explicitly supplied,
    avoiding fabricated `inputs.publish_only=false`.
    """
    outcomes = outcomes or {}
    order = _topological_order(jobs)
    results: dict[str, str] = {}
    workflow_cancelled = False
    if event_name == "workflow_dispatch":
        inputs: dict[str, Any] = {
            "publish_only": False if publish_only is None else bool(publish_only)
        }
    else:
        inputs = {} if publish_only is None else {"publish_only": bool(publish_only)}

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


def strip_bash_comments(script: str) -> str:
    """Strip unquoted Bash comments so commented-out commands never pass checks."""
    out_lines: list[str] = []
    in_single = False
    in_double = False
    for line in script.splitlines():
        buf: list[str] = []
        idx = 0
        length = len(line)
        while idx < length:
            ch = line[idx]
            if in_single:
                buf.append(ch)
                if ch == "'":
                    in_single = False
                idx += 1
            elif in_double:
                buf.append(ch)
                if ch == "\\" and idx + 1 < length:
                    buf.append(line[idx + 1])
                    idx += 2
                else:
                    if ch == '"':
                        in_double = False
                    idx += 1
            else:
                if ch == "\\" and idx + 1 < length:
                    buf.append(ch)
                    buf.append(line[idx + 1])
                    idx += 2
                elif ch == "'":
                    in_single = True
                    buf.append(ch)
                    idx += 1
                elif ch == '"':
                    in_double = True
                    buf.append(ch)
                    idx += 1
                elif ch == "#" and (idx == 0 or line[idx - 1].isspace()):
                    break
                else:
                    buf.append(ch)
                    idx += 1
        cleaned = "".join(buf).rstrip()
        if cleaned:
            out_lines.append(cleaned)
    return "\n".join(out_lines)


def _validate_jobs_structure(jobs: Any) -> list[str]:
    """Validate job/if/needs/steps/run types before DAG simulation."""
    errors: list[str] = []
    if not isinstance(jobs, dict):
        return ["top-level 'jobs' must be a YAML mapping"]

    for job_id, job in jobs.items():
        if not isinstance(job, dict):
            errors.append(f"job {job_id!r} must be a YAML mapping")
            continue
        if "if" in job and not isinstance(job["if"], str):
            errors.append(
                f"job {job_id!r} field 'if' must be a string, got {type(job['if']).__name__}"
            )
        if "needs" in job:
            raw_needs = job["needs"]
            valid_needs = isinstance(raw_needs, str) or (
                isinstance(raw_needs, list)
                and all(isinstance(x, str) and x.strip() for x in raw_needs)
            )
            if not valid_needs:
                errors.append(
                    f"job {job_id!r} field 'needs' must be a string or list of strings, got {type(raw_needs).__name__}"
                )
        if "steps" in job:
            steps = job["steps"]
            if not isinstance(steps, list):
                errors.append(
                    f"job {job_id!r} field 'steps' must be a list, got {type(steps).__name__}"
                )
            else:
                for idx, step in enumerate(steps):
                    if not isinstance(step, dict):
                        errors.append(
                            f"job {job_id!r} steps[{idx}] must be a mapping"
                        )
                        continue
                    if "name" in step and not isinstance(step["name"], str):
                        errors.append(
                            f"job {job_id!r} steps[{idx}].name must be a string, got {type(step['name']).__name__}"
                        )
                    if "run" in step and not isinstance(step["run"], str):
                        errors.append(
                            f"job {job_id!r} steps[{idx}].run must be a string, got {type(step['run']).__name__}"
                        )
    return errors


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
        if (
            not isinstance(pub_only, dict)
            or pub_only.get("type") != "boolean"
            or pub_only.get("default") != "false"
        ):
            errors.append(
                "workflow_dispatch.inputs.publish_only must be boolean with default false"
            )
        if (
            not isinstance(src_run, dict)
            or src_run.get("type") != "string"
            or src_run.get("default") != ""
        ):
            errors.append(
                "workflow_dispatch.inputs.source_run_id must be string with default ''"
            )

    # 2. Validate jobs mapping and field types BEFORE touching needs/if/DAG.
    jobs = workflow.get("jobs")
    struct_errors = _validate_jobs_structure(jobs)
    if struct_errors:
        errors.extend(struct_errors)
        return errors
    assert isinstance(jobs, dict)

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

    # 3. Verify shared pointer serialization concurrency on updater-manifest.
    updater_concurrency = updater_job.get("concurrency")
    expected_concurrency = {
        "group": "desktop-updater-shared-pointers",
        "cancel-in-progress": "false",
        "queue": "max",
    }
    if updater_concurrency != expected_concurrency:
        errors.append(
            f"updater-manifest.concurrency must be {expected_concurrency!r}, got {updater_concurrency!r}"
        )

    # 4. Verify updater-manifest if-expression static safety and full truth table.
    updater_if = updater_job.get("if")
    updater_if_valid = False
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
            updater_if_valid = True

    if updater_if_valid and isinstance(updater_if, str):
        entry_modes: tuple[tuple[str, str, dict[str, Any], dict[str, str]], ...] = (
            (
                "push",
                "push",
                {},
                {"delivery-gate": "success", "build-source": "success", "release-draft": "success", "build": "success"},
            ),
            (
                "workflow_dispatch(publish_only=false)",
                "workflow_dispatch",
                {"publish_only": False},
                {"delivery-gate": "success", "build-source": "success", "release-draft": "success", "build": "success"},
            ),
            (
                "workflow_dispatch(publish_only=true)",
                "workflow_dispatch",
                {"publish_only": True},
                {"delivery-gate": "success", "build-source": "skipped", "release-draft": "skipped", "build": "skipped"},
            ),
        )
        for mode_label, event_name, mode_inputs, upstream_ancestors in entry_modes:
            for publish_result in ("success", "failure", "cancelled", "skipped"):
                for cancelled in (False, True):
                    ancestors = dict(upstream_ancestors, publish=publish_result)
                    expected = (not cancelled) and (publish_result == "success")
                    try:
                        actual = evaluate_job_condition(
                            updater_if,
                            event_name=event_name,
                            inputs=mode_inputs,
                            needs_results={"publish": publish_result},
                            ancestor_results=ancestors,
                            workflow_cancelled=cancelled,
                        )
                    except ExpressionError as exc:
                        errors.append(
                            f"updater-manifest.if evaluation failed for {mode_label}, publish={publish_result}, cancelled={cancelled}: {exc}"
                        )
                        continue
                    if actual != expected:
                        errors.append(
                            f"updater-manifest.if mismatch for {mode_label}, publish={publish_result}, cancelled={cancelled}: expected {expected}, got {actual}"
                        )

    # 5. Run full deterministic DAG simulation matrix across all 3 entry modes.
    matrix: list[tuple[str, dict[str, Any], str]] = [
        (
            "normal tag push all success",
            {"event_name": "push", "publish_only": None},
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
            "normal tag push publish failure",
            {
                "event_name": "push",
                "publish_only": None,
                "outcomes": {"publish": "failure"},
            },
            "skipped",
        ),
        (
            "normal workflow_dispatch publish failure",
            {
                "event_name": "workflow_dispatch",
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
            "normal tag push publish cancelled",
            {
                "event_name": "push",
                "publish_only": None,
                "outcomes": {"publish": "cancelled"},
            },
            "skipped",
        ),
        (
            "normal workflow_dispatch publish cancelled",
            {
                "event_name": "workflow_dispatch",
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
            "normal tag push build failure skips publish and updater-manifest",
            {
                "event_name": "push",
                "publish_only": None,
                "outcomes": {"build": "failure"},
            },
            "skipped",
        ),
        (
            "normal workflow_dispatch build failure skips publish and updater-manifest",
            {
                "event_name": "workflow_dispatch",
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
            "normal tag push workflow cancelled immediately after publish success",
            {
                "event_name": "push",
                "publish_only": None,
                "cancel_before": "updater-manifest",
            },
            "skipped",
        ),
        (
            "normal workflow_dispatch workflow cancelled immediately after publish success",
            {
                "event_name": "workflow_dispatch",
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
        if kwargs.get("publish_only") is True and not kwargs.get("outcomes") and not kwargs.get("cancel_before"):
            for skipped_job in SKIPPABLE_BUILD_JOBS:
                if sim.get(skipped_job) != "skipped":
                    errors.append(
                        f"DAG scenario '{label}': expected {skipped_job}='skipped', got {sim.get(skipped_job)!r}"
                    )
            if sim.get("publish") != "success":
                errors.append(
                    f"DAG scenario '{label}': expected publish='success', got {sim.get('publish')!r}"
                )

    # 6. Ensure updater-manifest never references outputs of skipped/non-needed jobs
    #    (both dot notation and bracket notation).
    for text_val in _iter_strings(updater_job):
        for match in _NEEDS_OUTPUT_REF_RE.finditer(text_val):
            ref_job = match.group(1) or match.group(2)
            if ref_job in SKIPPABLE_BUILD_JOBS or ref_job not in updater_needs:
                errors.append(
                    f"updater-manifest references outputs of skipped or non-needed job {ref_job!r}: {match.group(0)}"
                )

    # 7. Verify minimal permissions on updater-manifest.
    perms = updater_job.get("permissions")
    if perms != {"contents": "write"}:
        errors.append(
            f"updater-manifest.permissions must be {{'contents': 'write'}}, got {perms!r}"
        )

    # 8. Strictly lock updater-manifest steps: exact 2 named steps in exact order,
    #    no duplicates, shell: bash, non-empty run, NO step-level if / continue-on-error
    #    or other execution-altering keys.
    steps = updater_job.get("steps")
    if not isinstance(steps, list):
        errors.append("updater-manifest.steps must be a list")
        return errors

    if len(steps) != len(EXPECTED_UPDATER_STEP_NAMES):
        errors.append(
            f"updater-manifest must have exactly {len(EXPECTED_UPDATER_STEP_NAMES)} steps, got {len(steps)}"
        )

    step_names: list[str | None] = []
    has_invalid_step_name = False
    for idx, step in enumerate(steps):
        if not isinstance(step, dict):
            step_names.append(None)
            continue
        raw_name = step.get("name")
        if not isinstance(raw_name, str):
            errors.append(
                f"updater-manifest.steps[{idx}].name must be a string, got {type(raw_name).__name__}"
            )
            has_invalid_step_name = True
            step_names.append(None)
        else:
            step_names.append(raw_name)

    if not has_invalid_step_name:
        if len(set(step_names)) != len(step_names):
            errors.append(
                f"updater-manifest contains duplicate step names: {step_names!r}"
            )
        if tuple(step_names) != EXPECTED_UPDATER_STEP_NAMES:
            errors.append(
                f"updater-manifest steps must match exact names and order {list(EXPECTED_UPDATER_STEP_NAMES)!r}, got {step_names!r}"
            )

    for idx, step in enumerate(steps):
        if not isinstance(step, dict):
            errors.append(f"updater-manifest.steps[{idx}] is not a mapping")
            continue
        step_name = step.get("name", f"step-{idx}")
        extra_keys = sorted(set(step.keys()) - ALLOWED_UPDATER_STEP_KEYS)
        if extra_keys:
            errors.append(
                f"updater-manifest step {step_name!r} has forbidden execution keys {extra_keys!r} (only {sorted(ALLOWED_UPDATER_STEP_KEYS)!r} allowed)"
            )
        if step.get("shell") != "bash":
            errors.append(
                f"updater-manifest step {step_name!r} must explicitly set shell: bash, got {step.get('shell')!r}"
            )
        run_script = step.get("run")
        if not isinstance(run_script, str) or not run_script.strip():
            errors.append(
                f"updater-manifest step {step_name!r} must have a non-empty run script"
            )
            continue
        if "${{" in run_script:
            errors.append(
                f"updater-manifest step {step_name!r} interpolates GitHub Actions expression directly into run shell; pass via env instead"
            )
        effective_run = strip_bash_comments(run_script)
        if "set -euo pipefail" not in effective_run:
            errors.append(
                f"updater-manifest step {step_name!r} must enable 'set -euo pipefail'"
            )
        if (
            '[[ "$RELEASE_TAG" =~ ^desktop-v(0|[1-9][0-9]*)\\.(0|[1-9][0-9]*)\\.(0|[1-9][0-9]*)$ ]]'
            not in effective_run
        ):
            errors.append(
                f"updater-manifest step {step_name!r} must validate RELEASE_TAG strict semver format"
            )
        env_map = step.get("env")
        if not isinstance(env_map, dict):
            errors.append(f"updater-manifest step {step_name!r} missing env mapping")
        else:
            if set(env_map.keys()) != ALLOWED_UPDATER_ENV_KEYS:
                errors.append(
                    f"updater-manifest step {step_name!r} env keys must be {sorted(ALLOWED_UPDATER_ENV_KEYS)!r}, got {sorted(env_map.keys())!r}"
                )
            tag_expr = env_map.get("RELEASE_TAG", "")
            if tag_expr != "${{ github.event.inputs.tag || github.ref_name }}":
                errors.append(
                    f"updater-manifest step {step_name!r} env.RELEASE_TAG must be '${{{{ github.event.inputs.tag || github.ref_name }}}}', got {tag_expr!r}"
                )
            if env_map.get("GH_TOKEN") != "${{ secrets.GITHUB_TOKEN }}":
                errors.append(
                    f"updater-manifest step {step_name!r} env.GH_TOKEN must be '${{{{ secrets.GITHUB_TOKEN }}}}'"
                )

    # 9. Comment-stripped static checks on exact Republish and Restore steps.
    if len(steps) >= 2 and all(isinstance(s, dict) for s in steps[:2]):
        republish_run = strip_bash_comments(str(steps[0].get("run", "")))
        if "grep -q 'HTTP 404'" in republish_run or 'grep -q "HTTP 404"' in republish_run:
            errors.append(
                "updater-manifest republish step must parse real HTTP status line via gh api --include, not grep stderr"
            )
        republish_required = (
            'gh release download "$RELEASE_TAG" --repo "$GITHUB_REPOSITORY"',
            "--pattern latest.json --output latest.json",
            "jq -se ",
            "length == 1 and (.[0] |",
            '("desktop-v" + .version) == $tag',
            '.platforms | type == "object" and length > 0',
            "startswith($prefix)",
            'test("[/?#\\\\s]") | not',
            '.signature | type == "string"',
            'gh api --include "$endpoint"',
            'gh_api_get "repos/$GITHUB_REPOSITORY/releases/tags/desktop-updater"',
            '[[ "$HTTP_STATUS" == "404" ]]',
            '[[ "$HTTP_STATUS" == "200" ]]',
            'gh release create desktop-updater --repo "$GITHUB_REPOSITORY"',
            "--prerelease",
            '.tag_name == "desktop-updater" and (.assets | type == "array")',
            'length == 1 and (.[0].state == "uploaded")',
            "jq -ser ",
            "decision=$(jq -rn ",
            'split(".") | map(tonumber)',
            '[[ "$decision" == "preserve" ]]',
            '[[ "$decision" != "upload" ]]',
            'gh release upload desktop-updater latest.json --repo "$GITHUB_REPOSITORY" --clobber',
        )
        missing_republish = [
            frag for frag in republish_required if frag not in republish_run
        ]
        if missing_republish:
            errors.append(
                f"updater-manifest republish step missing effective guards: {missing_republish}"
            )
        else:
            dl_pos = republish_run.index("gh release download")
            jq_pos = republish_run.index("jq -se ")
            api_pos = republish_run.index(
                'gh_api_get "repos/$GITHUB_REPOSITORY/releases/tags/desktop-updater"'
            )
            decision_pos = republish_run.index("decision=$(jq -rn ")
            upload_pos = republish_run.index(
                'gh release upload desktop-updater latest.json --repo "$GITHUB_REPOSITORY" --clobber'
            )
            if not (dl_pos < jq_pos < api_pos < decision_pos < upload_pos):
                errors.append(
                    "updater-manifest republish step must order download -> jq -se validation -> desktop-updater HTTP status check -> explicit decision compare -> upload --clobber"
                )

        restore_run = strip_bash_comments(str(steps[1].get("run", "")))
        if "grep -q 'HTTP 404'" in restore_run or 'grep -q "HTTP 404"' in restore_run:
            errors.append(
                "updater-manifest restore-latest step must parse real HTTP status line via gh api --include, not grep stderr"
            )
        restore_required = (
            'gh api --include "$endpoint"',
            'gh_api_get "repos/$GITHUB_REPOSITORY/releases/latest"',
            '[[ "$HTTP_STATUS" == "404" ]]',
            '[[ "$HTTP_STATUS" == "200" ]]',
            "jq -ser ",
            "length == 1",
            '[[ "$CURRENT_LATEST_TAG" != "$RELEASE_TAG" ]]',
            'gh api --paginate --slurp "repos/$GITHUB_REPOSITORY/releases?per_page=100"',
            'all(.[0][]; type == "array")',
            '(.draft | type == "boolean") and (.prerelease | type == "boolean")',
            ".draft == false and .prerelease == false",
            "max_by(.ver)",
        )
        missing_restore = [
            frag for frag in restore_required if frag not in restore_run
        ]
        if missing_restore:
            errors.append(
                f"updater-manifest restore-latest step missing effective guards: {missing_restore}"
            )
        else:
            first_read = restore_run.index('read_latest_tag "$latest_body"')
            paginate_pos = restore_run.index(
                'gh api --paginate --slurp "repos/$GITHUB_REPOSITORY/releases?per_page=100"'
            )
            second_read = restore_run.find(
                'read_latest_tag "$latest_body"', paginate_pos
            )
            edit_pos = restore_run.index('gh release edit "$target_cli_tag"')
            if not (first_read < paginate_pos < second_read < edit_pos):
                errors.append(
                    "updater-manifest restore-latest step must re-read /releases/latest after pagination and before gh release edit"
                )
        if not re.search(
            r'gh release edit "\$target_cli_tag" --repo "\$GITHUB_REPOSITORY" --latest(?:\s|$)',
            restore_run,
        ):
            errors.append(
                "updater-manifest restore-latest step must run exact standalone '--latest' edit on $target_cli_tag"
            )
        if not re.search(
            r'gh release edit "\$RELEASE_TAG" --repo "\$GITHUB_REPOSITORY" --latest=false(?:\s|$)',
            restore_run,
        ):
            errors.append(
                "updater-manifest restore-latest step must run exact '--latest=false' fallback on $RELEASE_TAG"
            )

    # 10. Preserve critical publish_only security guards in publish job.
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
            rec_run = strip_bash_comments(str(recovery_step.get("run", "")))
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
        if prepare_step is None or "sha256sum --check --strict" not in strip_bash_comments(
            str(prepare_step.get("run", ""))
        ):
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
