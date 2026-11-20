#!/usr/bin/env python3
"""Pull gitleaks' own literal test cases out of its rule generators.

gitleaks keeps each rule's true and false positives in Go
(cmd/generate/config/rules/*.go). Most true positives are generated at run
time; the ones written out as string literals, and every false positive, are
collected here into gitleaks-cases.tsv so OmniMem's loader can be held to them.

    extract_gitleaks_cases.py <gitleaks checkout> > gitleaks-cases.tsv

Each line: <rule id> TAB <tp|fp> TAB <the case, JSON-encoded>.
"""
import json, pathlib, re, sys

root = pathlib.Path(sys.argv[1])


def literals(block):
    """Top-level elements of a Go slice body that are a single string literal."""
    out, i, n = [], 0, len(block)
    while i < n:
        # one element runs to the next top-level comma
        start, depth, parts, only_literal = i, 0, [], True
        while i < n:
            c = block[i]
            if c == '"':
                j = i + 1
                while block[j] != '"':
                    j += 2 if block[j] == "\\" else 1
                parts.append(json.loads('"' + go_to_json(block[i + 1 : j]) + '"'))
                i = j + 1
            elif c == "`":
                j = block.index("`", i + 1)
                parts.append(block[i + 1 : j])
                i = j + 1
            elif block.startswith("//", i):
                i = block.index("\n", i) if "\n" in block[i:] else n
            elif c in "({[":
                depth += 1; only_literal = False; i += 1
            elif c in ")}]":
                depth -= 1; i += 1
            elif c == "," and depth == 0:
                i += 1
                break
            else:
                if not c.isspace():
                    only_literal = False
                i += 1
        if only_literal and len(parts) == 1:
            out.append(parts[0])
    return out


def go_to_json(s):
    # Go escapes JSON lacks: \xNN, \a, \v, \'
    s = re.sub(r"\\x([0-9a-fA-F]{2})", lambda m: "\\u00" + m.group(1), s)
    return s.replace("\\a", "\\u0007").replace("\\v", "\\u000b").replace("\\'", "'")


def slice_body(text, at):
    """The text between the braces of the slice literal opening at or after `at`."""
    i = text.index("{", at)
    depth, j = 0, i
    while True:
        c = text[j]
        if c == '"':
            j += 1
            while text[j] != '"':
                j += 2 if text[j] == "\\" else 1
        elif c == "`":
            j = text.index("`", j + 1)
        elif c == "{":
            depth += 1
        elif c == "}":
            depth -= 1
            if depth == 0:
                return text[i + 1 : j]
        j += 1


for path in sorted((root / "cmd/generate/config/rules").glob("*.go")):
    text = path.read_text()
    for func in re.split(r"\nfunc ", text)[1:]:
        ids = re.findall(r'RuleID:\s+"([^"]+)"', func)
        if len(ids) != 1:
            continue
        for kind in ("tps", "fps"):
            for m in re.finditer(rf"\b{kind}\s*:?=\s*\[\]string\s*\{{", func):
                try:
                    cases = literals(slice_body(func, m.start()))
                except (ValueError, IndexError, json.JSONDecodeError):
                    continue
                for case in cases:
                    # GitHub's push protection refuses these two shapes as live
                    # credentials, so they are written broken by a marker that
                    # tests/gitleaks.rs takes back out.
                    line = json.dumps(case).replace("ops_eyJ", "ops_<:cut:>eyJ").replace("T3BlbkFJ", "T3Blb<:cut:>kFJ")
                    print(f"{ids[0]}\t{kind[:2]}\t{line}")
