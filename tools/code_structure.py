#!/usr/bin/env python3
"""The code-structure rules' checks (standing rules adopted 2026-11-20; each
repository's CONTRIBUTING.md states them in full; decisions/038 in
meridian-design is their record). The copies in core, the SDK and the CLI
share their common checks, each holding those its repository runs; they are
not byte for byte the same. Standard library only.

    python3 tools/code_structure.py interims [--write]
    python3 tools/code_structure.py pins
    python3 tools/code_structure.py shellouts
    python3 tools/code_structure.py size --base <ref>
    python3 tools/code_structure.py failing-first --base <ref>
    python3 tools/code_structure.py licences
    python3 tools/code_structure.py baselines --base <ref>
    python3 tools/code_structure.py --self-test

Each reads its settings from tools/code-structure.toml:

    roadmap_version   the version this repository is building (S4), e.g. "v31a"
    interims_register the register S4 writes from the markers
    pins_allowlist    S5's listed exceptions, each with its INTERIM marker
    shellouts         S9: the source globs read, and the kinds file
    size_baseline     S2: the files over the limit today, with their lines
    size_exempt       S2: generated and vendored globs
    licence_scan      S10: the globs that ship under Apache-2.0
    notice            S10: true where NOTICE must ship beside LICENSE
    notices_extra     S10: the files the notices generator adds by crate
    licence_lists     S10: the licence lists that are one list (FILE:key)

S4  INTERIM(vNN): reason. A marker is `INTERIM(` then a version (v31a, v32),
    `):` and a reason. A marker whose version is the roadmap version or
    earlier fails: its stop-gap was due. The register is generated from the
    markers and a stale one fails, as a generated file does (S3). Moving a
    marker to a later version needs the product owner's word and a
    `Baseline-Change:` trailer naming the marker (`baselines` reads the
    register at the base: a marker of the same file and reason at a later
    version now has moved).
S5  A dependency on another repository is an immutable reference: a released
    version or a full commit SHA, never a branch or a sibling checkout. Read
    in Cargo.toml (git rev, no branch or tag, no path outside the repo),
    pyproject.toml (git+ URLs at a full SHA) and .github/workflows (`uses:`
    at a version or a full SHA; a checkout of another repository at a full
    SHA or a version). An exception is listed with its INTERIM marker.
S9  Each kubectl and helm call in the CLI's source names its kind (tool, verb
    and, for a verb that takes one, the resource) in an `// S9:` comment,
    and each kind is listed with its reason. A helper that passes its
    caller's arguments on is followed to its calls. A kind called and not
    listed fails, and so does one listed and not called. A new kind needs
    its reason and a `Baseline-Change:` trailer naming it; the number listed
    with no reason only goes down.
S2  A hand-written file over 1,500 lines, per change against the merge base
    with <ref>: a listed one grows only where a line `Size-Exception: <path>:
    <reason>` in the change's commits names it; a new one, or one crossing
    the limit, fails with no trailer route. A row names a file over the limit
    when the rule was adopted, at its figure then or its lowest since; it is
    the list a `Size-Exception:` may name, and is never raised.
S7  Every `Failing-First: <file>::<test name>` line in the change names a
    test found in a file that is there and that the change touches; a fix,
    a branch whose name starts `fix-` (GITHUB_HEAD_REF in CI), carries one.
S10 What ships under Apache-2.0 (licence_scan) carries no GPL or AGPL
    licence text; where notice is set, NOTICE ships beside LICENSE. Each
    row of notices_extra names a crate at a version Cargo.lock holds and a
    file that is here, so a moved crate's file is read again; the lists
    licence_lists names (the gate's allow-list, the notices generator's
    accepted list) are one list. meridian-core's checks, as they are.
    Baselines and allowlists change only in a commit with a
    `Baseline-Change:` trailer saying why, and a ratchet's baseline only goes
    down.

Exit: 0 holds, 1 broken (each finding said), 2 asked wrongly.
"""

from __future__ import annotations

import fnmatch
import os
import re
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path

LIMIT = 1500
MARKER = re.compile(r"INTERIM\((v\d+[a-z]?)\)(:\s*\S.*)?")
SHA = re.compile(r"^[0-9a-f]{40}$")
VERSION = re.compile(r"^v?\d+(\.\d+)*$")
TRAILER = "Baseline-Change:"


def version_key(version: str) -> tuple[int, str]:
    m = re.fullmatch(r"v(\d+)([a-z]?)", version)
    if not m:
        raise ValueError(f"{version!r} is not a roadmap version (v31a, v32)")
    return int(m.group(1)), m.group(2)


def tracked(root: Path) -> list[str]:
    out = subprocess.run(["git", "-C", str(root), "ls-files"], capture_output=True, text=True)
    if out.returncode != 0:
        raise SystemExit(f"code-structure: git ls-files: {out.stderr.strip()}")
    return [line for line in out.stdout.splitlines() if (root / line).is_file()]


def matches(path: str, globs: list[str]) -> bool:
    return any(fnmatch.fnmatch(path, glob) for glob in globs)


def text_of(root: Path, path: str) -> str | None:
    try:
        return (root / path).read_text(encoding="utf-8")
    except (UnicodeDecodeError, OSError):
        return None


# ── S4 ──────────────────────────────────────────────────────────────────────


def markers(root: Path, files: list[str], skip: list[str]) -> tuple[list[tuple[str, str, str]], list[str]]:
    """Each marker as (version, place, reason), and each malformed one said."""
    found, malformed = [], []
    for path in files:
        if matches(path, skip):
            continue
        text = text_of(root, path)
        if text is None or "INTERIM(v" not in text:
            continue
        for n, line in enumerate(text.splitlines(), 1):
            for m in MARKER.finditer(line):
                if not m.group(2):
                    malformed.append(f"S4: {path}:{n}: INTERIM({m.group(1)}) names no reason; "
                                     f"write `INTERIM({m.group(1)}): <why, and what ends it>`")
                    continue
                reason = m.group(2)[1:].strip().rstrip("*/#-> ").strip()
                found.append((m.group(1), f"{path}:{n}", reason))
    return found, malformed


def register(found: list[tuple[str, str, str]], version: str) -> str:
    lines = [f"# Interims (S4), generated from the INTERIM(vNN) markers by "
             f"`tools/code_structure.py interims --write`. Roadmap version: {version}.",
             "# version\tplace\treason"]
    for v, place, reason in sorted(found, key=lambda f: (version_key(f[0]), f[1])):
        lines.append(f"{v}\t{place}\t{reason}")
    return "\n".join(lines) + "\n"


def check_interims(root: Path, cfg: dict, write: bool) -> list[str]:
    version = cfg["roadmap_version"]
    version_key(version)
    out = root / cfg["interims_register"]
    found, failures = markers(root, tracked(root), [cfg["interims_register"], "tools/code_structure.py"])
    for v, place, reason in found:
        if version_key(v) <= version_key(version):
            failures.append(f"S4: {place}: INTERIM({v}) is due: the roadmap version is {version}. "
                            "End the stop-gap, or move its version with the product owner's word "
                            "and a trailer saying so")
    wanted = register(found, version)
    if write:
        out.write_text(wanted, encoding="utf-8")
    elif text_of(root, cfg["interims_register"]) != wanted:
        failures.append(f"S4: {cfg['interims_register']} is not the markers' register; run "
                        "`python3 tools/code_structure.py interims --write`")
    return failures


def moved_interims(root: Path, cfg: dict, base: str) -> list[tuple[str, str, str]]:
    """Each marker now at a later version than the base's register held it,
    as (place, version then, version now). A marker is the same one when its
    file and reason are."""
    then: dict[tuple[str, str], str] = {}
    for line in git(root, "show", f"{base}:{cfg['interims_register']}").splitlines():
        parts = line.split("\t")
        if line.startswith("#") or len(parts) != 3:
            continue
        version, place, reason = parts
        then[(place.rsplit(":", 1)[0], reason)] = version
    found, _ = markers(root, tracked(root), [cfg["interims_register"], "tools/code_structure.py"])
    moved = []
    for version, place, reason in found:
        was = then.get((place.rsplit(":", 1)[0], reason))
        if was and version_key(version) > version_key(was):
            moved.append((place, was, version))
    return moved


# ── S5 ──────────────────────────────────────────────────────────────────────


def cargo_pins(path: str, text: str) -> list[str]:
    failures = []
    data = tomllib.loads(text)
    tables = []
    for key in ("dependencies", "dev-dependencies", "build-dependencies"):
        tables.append((key, data.get(key, {})))
        tables.append((f"workspace.{key}", data.get("workspace", {}).get(key, {})))
    for target, spec in data.get("target", {}).items():
        for key in ("dependencies", "dev-dependencies", "build-dependencies"):
            tables.append((f"target.{target}.{key}", spec.get(key, {})))
    for where, table in tables:
        for name, dep in table.items():
            if not isinstance(dep, dict):
                continue
            if "git" in dep:
                if "branch" in dep or "tag" in dep or not SHA.match(str(dep.get("rev", ""))):
                    failures.append(f"S5: {path} [{where}] {name}: a git dependency at "
                                    f"{dep.get('branch') or dep.get('tag') or dep.get('rev') or 'its default branch'}; "
                                    "pin `rev` to a full commit SHA")
            if "path" in dep and str(dep["path"]).startswith(".."):
                failures.append(f"S5: {path} [{where}] {name}: a sibling checkout ({dep['path']}); "
                                "depend on a release or a full commit SHA")
    return failures


def pyproject_pins(path: str, text: str) -> list[str]:
    failures = []
    data = tomllib.loads(text)
    project = data.get("project", {})
    deps = list(project.get("dependencies", []))
    for extra in project.get("optional-dependencies", {}).values():
        deps += extra
    for group in data.get("dependency-groups", {}).values():
        deps += [d for d in group if isinstance(d, str)]
    for dep in deps:
        if "git+" in dep:
            ref = dep.rsplit("@", 1)[-1] if dep.count("@") >= 2 else ""
            if not SHA.match(ref.split("#")[0]):
                failures.append(f"S5: {path}: {dep}: a git dependency not at a full commit SHA")
        if "file:" in dep or re.search(r"@\s*\.\.?/", dep):
            failures.append(f"S5: {path}: {dep}: a sibling checkout")
    return failures


def workflow_pins(path: str, text: str, own: str) -> list[str]:
    failures = []
    steps = re.split(r"\n(?=\s*- )", text)
    for step in steps:
        for m in re.finditer(r"uses:\s*([^\s#'\"]+)", step):
            used = m.group(1)
            if used.startswith(("./", "docker://")):
                continue
            ref = used.rsplit("@", 1)[-1] if "@" in used else ""
            if not (SHA.match(ref) or VERSION.match(ref)):
                failures.append(f"S5: {path}: uses {used}: not a released version or a full SHA")
        repo = re.search(r"\brepository:\s*['\"]?([\w.-]+/[\w.-]+)", step)
        if repo and repo.group(1) != own:
            ref = re.search(r"\bref:\s*['\"]?([^\s'\"#]+)", step)
            value = ref.group(1) if ref else "its default branch"
            if not (SHA.match(value) or VERSION.match(value)):
                failures.append(f"S5: {path}: checks out {repo.group(1)} at {value}: not a "
                                "released version or a full SHA")
    return failures


def check_pins(root: Path, cfg: dict) -> list[str]:
    failures = []
    own = cfg["repository"]
    for path in tracked(root):
        name = Path(path).name
        text = text_of(root, path)
        if text is None:
            continue
        if name == "Cargo.toml":
            failures += cargo_pins(path, text)
        elif name == "pyproject.toml" and not matches(path, cfg.get("pins_skip", [])):
            failures += pyproject_pins(path, text)
        elif path.startswith(".github/workflows/") and name.endswith((".yml", ".yaml")):
            failures += workflow_pins(path, text, own)
    listed = cfg.get("pins_allowlist")
    allowed: list[str] = []
    if listed and (root / listed).exists():
        for n, line in enumerate((root / listed).read_text(encoding="utf-8").splitlines(), 1):
            if not line.strip() or line.startswith("#"):
                continue
            entry, _, why = line.partition(" # ")
            if not MARKER.search(why) or not MARKER.search(why).group(2):
                failures.append(f"S5: {listed}:{n}: an exception with no `INTERIM(vNN): reason`")
            allowed.append(entry.strip())
    return [f for f in failures if not any(a and a in f for a in allowed)]


# ── S9 ──────────────────────────────────────────────────────────────────────
#
# Every kubectl or helm call names its kind, tool + verb (+ resource, for a
# verb that takes one), in an `// S9: kubectl get secret` comment on its lines
# or above its statement (several kinds separated by `;`), and every kind is
# listed with its reason in the kinds file. What is a call is read from the
# code, not trusted to the comments:
# - a "kubectl" or "helm" string literal given to a call is a call;
# - a function or closure that hands one of its own string or list
#   parameters to a call's verb or resource (or as the whole argument list)
#   is a wrapper; each call of it names its kind instead, found by name, to a
#   fixed point. A helper can move a call; it cannot hide its kind;
# - a tool name outside a call fails: its kind would be out of sight;
# - each word of a named kind is in a string of that file, of a function its
#   function calls, or of a wrapper, so a comment cannot name a kind the code
#   does not have. A kubectl resource is listed by its plural name.

TOOL_LITERAL = re.compile(r"^(kubectl|helm)$")
KIND = re.compile(r"^(kubectl|helm)((?: -{0,2}[a-z0-9][a-z0-9-]*){1,2})$")
ANNOTATION = re.compile(r"//\s*S9:\s*(.*)")
WORD = re.compile(r"-{0,2}[a-z0-9][a-z0-9-]*")
IDENT = re.compile(r"(?<![\w.:])([A-Za-z_]\w*)")
STRINGLIKE = re.compile(r"\bstr\b|\bString\b|\bVec\b|\[")
# The verbs that take no resource: the word after one is a name, not part of
# its kind. Any other verb's next word is its resource.
NO_RESOURCE = {
    "kubectl": {"logs", "exec", "cp", "apply", "cluster-info", "version", "debug", "port-forward",
                "run", "attach", "proxy", "drain", "cordon", "uncordon", "taint"},
    "helm": {"install", "upgrade", "uninstall", "status", "list", "history", "rollback", "version",
             "template", "lint", "package", "pull", "push", "test", "env"},
}


# kubectl's resources, by the plural name a kind is listed under; a short or
# singular name in the code or a comment stands for it.
RESOURCES = {"configmaps", "cronjobs", "daemonsets", "deployments", "endpoints", "events",
             "ingressclasses", "ingresses", "jobs", "leases", "namespaces", "networkpolicies",
             "nodes", "persistentvolumeclaims", "persistentvolumes", "poddisruptionbudgets", "pods",
             "replicasets", "rolebindings", "roles", "secrets", "serviceaccounts", "services",
             "statefulsets", "storageclasses"}
SHORT = {"cm": "configmaps", "cj": "cronjobs", "ds": "daemonsets", "deploy": "deployments",
         "ns": "namespaces", "netpol": "networkpolicies", "pvc": "persistentvolumeclaims",
         "pv": "persistentvolumes", "pdb": "poddisruptionbudgets", "po": "pods", "rs": "replicasets",
         "sa": "serviceaccounts", "svc": "services", "sts": "statefulsets", "sc": "storageclasses"}


def resource(word: str) -> str:
    """A kubectl resource by its plural name."""
    for name in (SHORT.get(word, word), word + "s", word + "es", word[:-1] + "ies"):
        if name in RESOURCES:
            return name
    return word


def canonical(kind: str) -> str:
    """A kind with its kubectl resource by its plural name."""
    words = kind.split()
    if words[0] == "kubectl" and len(words) == 3:
        words[2] = resource(words[2])
    return " ".join(words)


def rust_lex(text: str) -> tuple[str, list[tuple[int, int, str]]]:
    """The text with comments and strings' contents blanked (offsets kept),
    and each string literal as (start, end, content)."""
    out, strings, i, n = list(text), [], 0, len(text)

    def blank(a: int, b: int) -> None:
        for k in range(a, b):
            if out[k] != "\n":
                out[k] = " "

    while i < n:
        c = text[i]
        word_before = i > 0 and (text[i - 1].isalnum() or text[i - 1] == "_")
        if text.startswith("//", i):
            j = text.find("\n", i)
            j = n if j < 0 else j
            blank(i, j)
            i = j
        elif text.startswith("/*", i):
            depth, j = 1, i + 2
            while j < n and depth:
                if text.startswith("/*", j):
                    depth, j = depth + 1, j + 2
                elif text.startswith("*/", j):
                    depth, j = depth - 1, j + 2
                else:
                    j += 1
            blank(i, j)
            i = j
        elif not word_before and (m := re.match(r'b?r(#*)"', text[i:i + 260])):
            close, start = '"' + m.group(1), i + len(m.group(0))
            j = text.find(close, start)
            j = n if j < 0 else j
            strings.append((i, j + len(close), text[start:j]))
            blank(start, j)
            i = j + len(close)
        elif c == '"' or (c == "b" and not word_before and text.startswith('b"', i)):
            start = i + (2 if c == "b" else 1)
            j = start
            while j < n and text[j] != '"':
                j += 2 if text[j] == "\\" else 1
            strings.append((i, j + 1, text[start:j]))
            blank(start, j)
            i = j + 1
        elif c == "'" and (m := re.match(r"'(\\.[^']*|[^\\'])'", text[i:i + 12])):
            blank(i + 1, i + len(m.group(0)) - 1)
            i += len(m.group(0))
        else:
            i += 1
    return "".join(out), strings


def closing(code: str, i: int) -> int:
    """The index of the bracket that closes the one at i."""
    pairs = {"(": ")", "[": "]", "{": "}"}
    depth, j = 0, i
    while j < len(code):
        if code[j] in pairs:
            depth += 1
        elif code[j] in ")]}":
            depth -= 1
            if depth == 0:
                return j
        j += 1
    return len(code) - 1


def split_top(code: str, a: int, b: int) -> list[tuple[int, int]]:
    """code[a:b] split at the commas outside brackets, as spans."""
    spans, depth, start = [], 0, a
    for j in range(a, b):
        if code[j] in "([{":
            depth += 1
        elif code[j] in ")]}":
            depth -= 1
        elif code[j] == "," and depth == 0:
            spans.append((start, j))
            start = j + 1
    if code[start:b].strip():
        spans.append((start, b))
    return spans


def test_regions(code: str) -> list[tuple[int, int]]:
    regions = []
    for m in re.finditer(r"#\[cfg\(test\)\]", code):
        j = m.end()
        while j < len(code) and code[j] not in "{;":
            j += 1
        if j < len(code) and code[j] == "{":
            regions.append((m.start(), closing(code, j)))
    return regions


def parameters(parts: list[str]) -> tuple[list[tuple[str, bool]], bool]:
    """Each parameter as (name, string-like), self aside, and whether there
    was a self."""
    params, method = [], False
    for part in parts:
        name, typed, kind = part.partition(":")
        name = name.strip().replace("mut ", "").lstrip("&").strip()
        if name.endswith("self"):
            method = True
        elif name:
            params.append((name, bool(STRINGLIKE.search(kind)) or not typed))
    return params, method


def scopes(code: str) -> list[dict]:
    """Each fn and named closure: name, whether a method, parameters, body."""
    found = []
    arrows = code.replace("->", "=>")
    for m in re.finditer(r"\bfn\s+(\w+)\s*", code):
        j = m.end()
        if code[j:j + 1] == "<":
            depth = 0
            while j < len(code):
                depth += {"<": 1, ">": -1}.get(arrows[j], 0)
                j += 1
                if depth == 0:
                    break
        if code[j:j + 1] != "(":
            continue
        end = closing(code, j)
        params, method = parameters([arrows[a:b] for a, b in split_top(arrows, j + 1, end)])
        k = end
        while k < len(code) and code[k] not in "{;":
            k += 1
        if k < len(code) and code[k] == "{":
            line_start = code.rfind("\n", 0, m.start()) + 1
            public = re.search(r"\bpub\b", code[line_start:m.start()]) is not None
            found.append({"name": m.group(1), "method": method, "params": params,
                          "span": (k, closing(code, k)), "within": None if public or method else "module"})
    for m in re.finditer(r"\blet\s+(?:mut\s+)?(\w+)\s*=\s*(?:move\s+)?\|([^|]*)\|", code):
        params, _ = parameters(m.group(2).split(","))
        j, depth = m.end(), 0
        while j < len(code) and not (code[j] == ";" and depth == 0):
            depth += 1 if code[j] in "([{" else -1 if code[j] in ")]}" else 0
            j += 1
        found.append({"name": m.group(1), "method": False, "params": params, "span": (m.end(), j),
                      "within": (m.start(), j)})
    for closure in found:
        if isinstance(closure["within"], tuple):
            around = [s for s in found if not isinstance(s["within"], tuple)
                      and s["span"][0] <= closure["within"][0] <= s["span"][1]]
            if around:
                closure["within"] = min((s["span"] for s in around), key=lambda s: s[1] - s[0])
    return found


def kind_names(code: str, strings: dict[int, str], spans: list[tuple[int, int]], tool: str) -> set[str]:
    """The names that reach a call's kind: a list given in place gives those
    in its verb's place and, for a verb that takes one, its resource's; any
    other argument gives all of its own."""
    names: set[str] = set()

    def idents(a: int, b: int) -> None:
        names.update(IDENT.findall(code[a:b]))
        names.update(n for s, c in strings.items() if a <= s < b for n in re.findall(r"\{(\w+)", c))

    for a, b in spans:
        if not re.match(r"\s*&?\s*(?:vec!\s*)?\[", code[a:b]):
            idents(a, b)
            continue
        open_at = code.index("[", a)
        places = 2
        for n, (ea, eb) in enumerate(split_top(code, open_at + 1, closing(code, open_at))):
            if n >= places:
                break
            lead = ea + len(code[ea:eb]) - len(code[ea:eb].lstrip())
            if lead not in strings:
                idents(ea, eb)
            elif strings[lead].startswith("-"):
                break
            elif n == 0 and strings[lead] in NO_RESOURCE.get(tool, set()):
                places = 1
    return names


def shellout_sites(root: Path, cfg: dict) -> tuple[list[dict], list[str], dict, dict]:
    """Each call that must name its kind, the findings on the way, the
    wrappers ((name, method): tools and parameter places), and the files."""
    spec = cfg["shellouts"]
    files = {}
    for path in tracked(root):
        if matches(path, spec["count"]) and not matches(path, spec.get("skip", [])):
            text = text_of(root, path) or ""
            code, strings = rust_lex(text)
            files[path] = {"text": text, "code": code, "strings": strings, "tests": test_regions(code),
                           "scopes": scopes(code), "at": {s: c for s, _, c in strings}}

    def in_tests(f: dict, i: int) -> bool:
        return any(a <= i <= b for a, b in f["tests"])

    def scope_of(f: dict, i: int) -> dict | None:
        inside = [s for s in f["scopes"] if s["span"][0] <= i <= s["span"][1]]
        return min(inside, key=lambda s: s["span"][1] - s["span"][0]) if inside else None

    findings: list[str] = []
    literal_sites = []
    for path, f in files.items():
        code = f["code"]
        for start, end, content in f["strings"]:
            if not TOOL_LITERAL.match(content) or in_tests(f, start):
                continue
            line = code.count("\n", 0, start) + 1
            j, depth = start - 1, 0
            while j >= 0 and not (code[j] in "([{;" and depth == 0):
                depth += 1 if code[j] in ")]}" else -1 if code[j] in "([{" else 0
                j -= 1
            if j < 0 or code[j] != "(":
                findings.append(f"S9: {path}:{line}: \"{content}\" outside a call: give it to the "
                                "call, so its kind is named where it is made")
                continue
            close = closing(code, j)
            if re.search(r"\bnew\s*$", code[:j]):
                lists, single, k = [], [], close + 1
                while m := re.match(r"\s*\.\s*(\w+)\s*\(", code[k:]):
                    o = k + m.end() - 1
                    {"args": lists, "arg": single}.get(m.group(1), []).append((o + 1, closing(code, o)))
                    k = closing(code, o) + 1
                spans = lists + single[:2]
            else:
                spans = [s for s in split_top(code, j + 1, close) if s[0] >= end][:1]
            last = max([close] + [b for _, b in spans])
            literal_sites.append({"path": path, "at": start, "line": line, "tools": {content},
                                  "spans": spans, "wrapper": None, "last": code.count("\n", 0, last) + 1})

    wrappers: dict[tuple[str, bool], dict] = {}
    while True:
        sites = list(literal_sites)
        for path, f in files.items():
            code = f["code"]
            for (name, method, within), wrapper in wrappers.items():
                # A closure is called within its function; a private fn within
                # its module and the modules under it; the rest anywhere.
                if within and not (path == within[0] or (len(within) == 2 and path.startswith(within[1]))):
                    continue
                for m in re.finditer(rf"\b{name}\b(?=\s*\()", code):
                    i = m.start()
                    before = code[max(0, i - 300):i]
                    dot = re.search(r"\.\s*$", before) is not None
                    if (in_tests(f, i) or re.search(r"\bfn\s+$", before)
                            or (within and len(within) == 3 and not within[1] <= i <= within[2])
                            or (method and not (dot or re.search(r"\bSelf\s*::\s*$", before)))
                            or (not method and dot)):
                        continue
                    o = code.index("(", m.end())
                    args = split_top(code, o + 1, closing(code, o))
                    last = code.count("\n", 0, closing(code, o)) + 1
                    shift = 1 if method and not dot else 0
                    sites.append({"path": path, "at": i, "line": code.count("\n", 0, i) + 1,
                                  "tools": wrapper["tools"], "wrapper": name, "last": last,
                                  "spans": [s for n, s in enumerate(args) if n - shift in wrapper["places"]]})
        grown, required = False, []
        for site in sites:
            f = files[site["path"]]
            scope = scope_of(f, site["at"])
            names: set[str] = set()
            for tool in site["tools"]:
                names |= kind_names(f["code"], f["at"], site["spans"], tool)
            places = {n for n, (p, stringlike) in enumerate(scope["params"]) if stringlike and p in names} \
                if scope else set()
            if not places:
                required.append(site)
                continue
            if scope["within"] == "module":
                stem = site["path"].removesuffix(".rs").removesuffix("/mod")
                within = (site["path"], "" if stem in ("src/main", "src/lib") else stem + "/")
            else:
                within = (site["path"], *scope["within"]) if scope["within"] else None
            known = wrappers.setdefault((scope["name"], scope["method"], within),
                                        {"tools": set(), "places": set()})
            if not (site["tools"] <= known["tools"] and places <= known["places"]):
                known["tools"] |= site["tools"]
                known["places"] |= places
                grown = True
        if not grown:
            break
    return required, list(dict.fromkeys(findings)), wrappers, files


def annotations_at(text: str, line: int, last: int) -> list[str]:
    """The kinds named for a call from this line to that: in an `// S9:`
    comment on its lines, on the lines of its statement above it, or just
    above that."""
    lines = text.splitlines()
    named = [kind.strip() for raw in lines[line:last] if (m := ANNOTATION.search(raw))
             for kind in m.group(1).split(";") if kind.strip()]
    k = line - 1
    while k >= 0:
        raw = lines[k]
        if k < line - 1:
            code = re.sub(r"//.*", "", raw).rstrip()
            if code and (code.endswith((";", "{", "}")) or ("=>" in code and code.endswith(","))):
                break
        if m := ANNOTATION.search(raw):
            named += [kind.strip() for kind in m.group(1).split(";") if kind.strip()]
        k -= 1
    return named


def read_kinds(text: str) -> dict[str, str]:
    """The kinds file: kind, a tab, and its reason (empty where none yet)."""
    kinds = {}
    for line in text.splitlines():
        if line.strip() and not line.startswith("#"):
            kind, _, reason = line.partition("\t")
            kinds[kind.strip()] = reason.strip()
    return kinds


def shellout_kinds(root: Path, cfg: dict) -> tuple[dict[str, list[str]], list[str]]:
    """Each kind named at a call, with its places, and the findings. A kind's
    words are looked for in the strings of the call's file, of the functions
    its function calls, and, for a wrapper's call, of the wrappers."""
    required, findings, wrappers, files = shellout_sites(root, cfg)

    def words_of(f: dict, a: int, b: int) -> set[str]:
        return {w for start, _, c in f["strings"] if a <= start <= b for w in WORD.findall(c.lower())}

    by_name: dict[str, set[str]] = {}
    wrapper_words: set[str] = set()
    for f in files.values():
        for s in f["scopes"]:
            found = words_of(f, *s["span"])
            by_name.setdefault(s["name"], set()).update(found)
            if any(k[:2] == (s["name"], s["method"]) for k in wrappers):
                wrapper_words |= found
    used: dict[str, list[str]] = {}
    for site in required:
        f = files[site["path"]]
        place = f"{site['path']}:{site['line']}"
        named = annotations_at(f["text"], site["line"], site["last"])
        what = f"this call of `{site['wrapper']}`" if site["wrapper"] else "this call"
        if not named:
            findings.append(f"S9: {place}: {what} names no kind; add `// S9: <tool> <verb> [<resource>]` "
                            "on its lines or above its statement")
            continue
        words = words_of(f, 0, len(f["code"]))
        inside = [s for s in f["scopes"] if s["span"][0] <= site["at"] <= s["span"][1]]
        for s in inside:
            for called in set(re.findall(r"\b(\w+)\s*\(", f["code"][s["span"][0]:s["span"][1]])):
                words |= by_name.get(called, set())
        if site["wrapper"]:
            words |= wrapper_words
        words |= {resource(w) for w in words}
        for kind in named:
            m = KIND.match(kind)
            if not m:
                findings.append(f"S9: {place}: `{kind}` is not a kind: <kubectl|helm> <verb> [<resource>]")
            elif m.group(1) not in site["tools"]:
                findings.append(f"S9: {place}: `{kind}` names {m.group(1)}; {what} runs "
                                f"{' or '.join(sorted(site['tools']))}")
            elif canonical(kind) != kind:
                findings.append(f"S9: {place}: write `{kind}` as `{canonical(kind)}`, by the "
                                "resource's plural name")
            elif missing := [w for w in m.group(2).split() if resource(w) not in words]:
                findings.append(f"S9: {place}: `{kind}`: {', '.join(missing)} is in no string of "
                                f"{site['path']} or of what it calls")
            else:
                used.setdefault(kind, []).append(place)
    return used, findings


def check_shellouts(root: Path, cfg: dict) -> list[str]:
    listed_at = cfg["shellouts"]["kinds"]
    listed = read_kinds(text_of(root, listed_at) or "")
    used, findings = shellout_kinds(root, cfg)
    for kind, places in sorted(used.items()):
        if kind not in listed:
            findings.append(f"S9: {places[0]}: `{kind}` is not in {listed_at}: call the deployment's API "
                            f"instead, or list it with its reason and a `{TRAILER}` trailer naming it")
    for kind in listed:
        if not KIND.match(kind):
            findings.append(f"S9: {listed_at}: `{kind}` is not a kind: <kubectl|helm> <verb> [<resource>]")
        elif canonical(kind) != kind:
            findings.append(f"S9: {listed_at}: `{kind}` is listed as `{canonical(kind)}`, by the "
                            "resource's plural name")
        elif kind not in used:
            findings.append(f"S9: {listed_at}: `{kind}` is no longer called: remove it, with a "
                            f"`{TRAILER}` trailer")
    return findings


# ── S2 ──────────────────────────────────────────────────────────────────────


def sizes(root: Path, cfg: dict) -> dict[str, int]:
    out = {}
    for path in tracked(root):
        if matches(path, cfg.get("size_exempt", [])):
            continue
        text = text_of(root, path)
        if text is not None:
            lines = text.count("\n")
            if lines > LIMIT:
                out[path] = lines
    return out


def read_size_baseline(root: Path, cfg: dict) -> dict[str, int]:
    held = {}
    for line in (root / cfg["size_baseline"]).read_text(encoding="utf-8").splitlines():
        if line.strip() and not line.startswith("#"):
            path, lines = line.split("\t")
            held[path] = int(lines)
    return held


SIZE_EXCEPTION = re.compile(r"^Size-Exception:\s*(\S+?):\s+(\S.*)$")


def lines_at(root: Path, rev: str, path: str) -> int | None:
    """`path`'s lines at `rev`, or None where it is not there (or not text)."""
    out = subprocess.run(["git", "-C", str(root), "show", f"{rev}:{path}"], capture_output=True)
    if out.returncode != 0:
        return None
    try:
        return out.stdout.decode("utf-8").count("\n")
    except UnicodeDecodeError:
        return None


def change_base(root: Path, base: str) -> str | None:
    """Where this change left `base`: their merge base, or None where `base`
    is not a commit here."""
    if not git(root, "rev-parse", "--verify", "--quiet", f"{base}^{{commit}}"):
        return None
    return git(root, "merge-base", base, "HEAD").strip() or None


def range_lines(root: Path, base: str, prefix: str) -> list[str]:
    """Each line of the change's commit messages (`base`..HEAD) that starts
    with `prefix`."""
    return [line.strip() for line in git(root, "log", "--format=%B", f"{base}..HEAD").splitlines()
            if line.strip().startswith(prefix)]


def renamed_from(root: Path, since: str) -> dict[str, str]:
    """Each path at HEAD that a rename since `since` brought, to the path it had."""
    found = {}
    for line in git(root, "diff", "-M", "--name-status", since, "HEAD").splitlines():
        parts = line.split("\t")
        if parts[0].startswith("R") and len(parts) == 3:
            found[parts[2]] = parts[1]
    return found


def check_size(root: Path, cfg: dict, base: str) -> tuple[list[str], list[str]]:
    """S2, per change (decisions/038): against the merge base with `base`, a
    listed file may grow only where a `Size-Exception: <path>: <reason>` line
    in the change's commits names it; a new file over the limit, or one that
    crosses it, has no trailer route. The failures, and a note per row the
    file has passed, so the gap is seen."""
    since = change_base(root, base)
    if since is None:
        return [f"S2: the base {base} is not a commit here, so what changed cannot be read: fetch it"], []
    held = read_size_baseline(root, cfg)
    listed = set(held)
    was = git(root, "show", f"{since}:{cfg['size_baseline']}")
    listed |= {l.split("\t")[0] for l in was.splitlines() if l.strip() and not l.startswith("#")}
    failures, named = [], set()
    for line in range_lines(root, base, "Size-Exception:"):
        m = SIZE_EXCEPTION.match(line)
        if not m:
            failures.append(f"S2: `{line}` is not `Size-Exception: <path>: <reason>`, one line per file")
        elif m.group(1) not in listed:
            failures.append(f"S2: `{line}` names {m.group(1)}, which has no row in {cfg['size_baseline']}; "
                            "only a listed file may grow, and any other is split")
        else:
            named.add(m.group(1))
    moved = renamed_from(root, since)
    now = sizes(root, cfg)
    for path, lines in sorted(now.items()):
        before = lines_at(root, since, moved.get(path, path))
        if before is None or before <= LIMIT:
            how = "is new" if before is None else f"had {before} at the merge base"
            failures.append(f"S2: {path} has {lines} lines, over {LIMIT}, and {how}: a file under the "
                            "limit stays under it, with no trailer route; split it")
        elif path not in held:
            failures.append(f"S2: {path} has {lines} lines, over {LIMIT}, and is not in "
                            f"{cfg['size_baseline']}: split it")
        elif lines > before and path not in named:
            failures.append(f"S2: {path} grew from {before} to {lines} lines in this change, over {LIMIT}; "
                            f"a line `Size-Exception: {path}: <reason>` in its commits names a growth")
    notes = [f"S2: {path} has {now[path]} lines today; its row is {row}"
             for path, row in sorted(held.items()) if now.get(path, 0) > row]
    return failures, notes


# ── S7 ──────────────────────────────────────────────────────────────────────

FAILING_FIRST = re.compile(r"^Failing-First:\s*(\S+?)::([A-Za-z_]\w*(?:::[A-Za-z_]\w*)*)(\[[^\]]*\])?$")


def branch_of(root: Path) -> str:
    """The branch this change is on: CI's head ref, else the local branch."""
    return os.environ.get("GITHUB_HEAD_REF") or git(root, "rev-parse", "--abbrev-ref", "HEAD").strip()


def check_failing_first(root: Path, base: str, branch: str) -> list[str]:
    """S7's trailer check (decisions/038): every `Failing-First:` line in the
    change is `Failing-First: <file>::<test name>`, its file there at the head,
    the name in it, and the file touched by the change; a fix, a branch named
    `fix-...`, carries one."""
    since = change_base(root, base)
    if since is None:
        return [f"S7: the base {base} is not a commit here, so what changed cannot be read: fetch it"]
    touched = set(git(root, "diff", "--name-only", since, "HEAD").split())
    lines = range_lines(root, base, "Failing-First:")
    failures = []
    for line in lines:
        m = FAILING_FIRST.match(line)
        if not m:
            failures.append(f"S7: `{line}` is not `Failing-First: <file>::<test name>`")
            continue
        path, test = m.group(1), m.group(2)
        text = text_of(root, path) if (root / path).is_file() else None
        if text is None:
            failures.append(f"S7: `{line}` names {path}, which is not a file here")
            continue
        missing = [part for part in test.split("::") if not re.search(rf"\b{re.escape(part)}\b", text)]
        if missing:
            failures.append(f"S7: `{line}`: {path} holds no {missing[-1]}")
        if path not in touched:
            failures.append(f"S7: `{line}`: this change does not touch {path}, so its test is not the fix's")
    if branch.startswith("fix-") and not lines:
        failures.append(f"S7: the branch {branch} is a fix, and no `Failing-First: <file>::<test name>` line "
                        "in its commits names the test it made pass")
    return failures


# ── S10 ─────────────────────────────────────────────────────────────────────

COPYLEFT = re.compile(r"GNU (Affero )?General Public License|SPDX-License-Identifier:\s*\(?\s*A?GPL")


def check_licences(root: Path, cfg: dict) -> list[str]:
    """What licence_scan names ships under Apache-2.0, whatever this
    repository's own licence: no GPL or AGPL text in it. With notice set,
    NOTICE ships beside LICENSE. And the release binary's notices' settings
    (notices_extra, licence_lists)."""
    failures = notices_extra(root, cfg) + licence_lists(root, cfg)
    files = tracked(root)
    if cfg.get("notice") and "NOTICE" not in files:
        failures.append("S10: no NOTICE beside LICENSE")
    for path in files:
        if path == "LICENSE" or not matches(path, cfg.get("licence_scan", [])):
            continue
        text = text_of(root, path)
        if text and COPYLEFT.search(text):
            failures.append(f"S10: {path} carries a GPL or AGPL licence, and it ships under "
                            "Apache-2.0")
    return failures


def notices_extra(root: Path, cfg: dict) -> list[str]:
    """Each row of `notices_extra` (crate, version, file, what it is) names a
    crate at a version Cargo.lock holds, and a file that is here (or
    `crate:<path>`, one the crate's package carries): once the lock moves the
    crate, the file is read again for the new version, never carried over."""
    table = cfg.get("notices_extra")
    if not table:
        return []
    lock = tomllib.loads(text_of(root, "Cargo.lock") or "")
    held = {(p.get("name"), p.get("version")) for p in lock.get("package", [])}
    failures = []
    for n, line in enumerate((text_of(root, table) or "").splitlines(), 1):
        if not line.strip() or line.startswith("#"):
            continue
        cols = line.split("\t")
        if len(cols) != 4 or not all(c.strip() for c in cols):
            failures.append(f"S10: {table}:{n} is not crate, version, file and what it is, tab-separated")
            continue
        crate, version, file, _ = cols
        if (crate, version) not in held:
            failures.append(f"S10: {table}:{n} names {crate} {version}, which Cargo.lock does not hold: "
                            f"read {file} again for the version it holds, and name that")
        if not file.startswith("crate:") and not (root / file).is_file():
            failures.append(f"S10: {table}:{n} names {file}, which is not here")
    return failures


def licence_lists(root: Path, cfg: dict) -> list[str]:
    """The licence lists `licence_lists` names (`FILE:dotted.key`) agree: the
    gate's allow-list and the notices generator's accepted list are one list."""
    named = cfg.get("licence_lists") or []
    found: dict[str, list[str]] = {}
    failures = []
    for spec in named:
        path, _, key = spec.partition(":")
        value: object = tomllib.loads(text_of(root, path) or "")
        for part in key.split("."):
            value = value.get(part) if isinstance(value, dict) else None
        if not isinstance(value, list):
            failures.append(f"S10: {path} has no list at {key}")
            continue
        found[spec] = [str(v) for v in value]
    lists = list(found.items())
    for spec, value in lists[1:]:
        first, theirs = lists[0]
        if set(value) != set(theirs):
            failures.append(f"S10: {spec} ({', '.join(sorted(set(value) ^ set(theirs)))} differ) is not "
                            f"{first}: the licences allowed and the licences accepted are one list")
    return failures


# ── Baselines change in the open ────────────────────────────────────────────


def git(root: Path, *args: str) -> str:
    out = subprocess.run(["git", "-C", str(root), *args], capture_output=True, text=True)
    return out.stdout if out.returncode == 0 else ""


def check_baselines(root: Path, cfg: dict, base: str) -> list[str]:
    files = [cfg["size_baseline"], cfg["interims_register"]]
    for key in ("pins_allowlist",):
        if cfg.get(key):
            files.append(cfg[key])
    if cfg.get("shellouts"):
        files.append(cfg["shellouts"]["kinds"])
    if cfg.get("output_baseline"):
        files.append(cfg["output_baseline"])
    if not git(root, "rev-parse", "--verify", "--quiet", f"{base}^{{commit}}"):
        return [f"the base {base} is not a commit here, so what changed cannot be read: fetch it"]
    changed = set(git(root, "diff", "--name-only", f"{base}...HEAD").split())
    watched = [f for f in files if f in changed and f != cfg["interims_register"]]
    failures = []
    trailers = [line for line in git(root, "log", "--format=%B", f"{base}..HEAD").splitlines()
                if line.startswith(TRAILER)]
    if watched and not trailers:
        failures.append(f"{', '.join(watched)} changed with no `{TRAILER}` trailer saying why")
    kinds_at = cfg.get("shellouts", {}).get("kinds")
    was = git(root, "show", f"{base}:{kinds_at}") if kinds_at in watched else ""
    if was:
        before, after = read_kinds(was), read_kinds(text_of(root, kinds_at) or "")
        for kind in sorted(set(after) - set(before)):
            if not after[kind]:
                failures.append(f"S9: {kinds_at}: `{kind}` is new and gives no reason; a new kind "
                                "enters with its reason")
            if not any(kind in line for line in trailers):
                failures.append(f"S9: `{kind}` is new in {kinds_at} with no `{TRAILER}` trailer line "
                                "naming it")
        unexplained = [sum(1 for reason in kinds.values() if not reason) for kinds in (before, after)]
        if unexplained[1] > unexplained[0]:
            failures.append(f"S9: {kinds_at} lists {unexplained[1]} kinds with no reason, up from "
                            f"{unexplained[0]}; that number only goes down")
    # A baseline new on this branch starts at today's figures: nothing to rise from.
    was = git(root, "show", f"{base}:{cfg['size_baseline']}")
    if cfg["size_baseline"] in watched and was:
        old = {l.split("\t")[0]: int(l.split("\t")[1]) for l in was.splitlines()
               if l.strip() and not l.startswith("#")}
        for path, lines in read_size_baseline(root, cfg).items():
            if lines > old.get(path, 0):
                failures.append(f"S2: {cfg['size_baseline']} raises {path} to {lines}; it only goes down")
    # The output budget (src/budget.rs measures it): each figure only goes down.
    at = cfg.get("output_baseline")
    was = git(root, "show", f"{base}:{at}") if at in watched else ""
    if was:
        def figures(text: str) -> dict[str, int]:
            return {l.split("\t")[0]: int(l.split("\t")[1]) for l in text.splitlines()
                    if l.strip() and not l.startswith("#")}
        old, new = figures(was), figures(text_of(root, at) or "")
        for name, figure in new.items():
            if name in old and figure > old[name]:
                failures.append(f"output: {at} raises {name} to {figure}; it only goes down")
    for place, was, now in moved_interims(root, cfg, base):
        if not any(f"INTERIM({was})" in line for line in trailers):
            failures.append(f"S4: {place}: INTERIM({was}) moved to INTERIM({now}) with no "
                            f"`{TRAILER}` trailer line naming INTERIM({was}); moving a marker's "
                            "version needs the product owner's word and a trailer saying so")
    return failures


# ── self-test: each check red on a planted violation ────────────────────────


def self_test() -> int:
    cases, failed = 0, []

    def expect(name: str, cond: bool) -> None:
        nonlocal cases
        cases += 1
        if not cond:
            failed.append(name)

    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        subprocess.run(["git", "init", "-q", str(root)], check=True)
        cfg = {"repository": "open-meridian/x", "roadmap_version": "v31a",
               "interims_register": "tools/interims.tsv", "size_baseline": "tools/size.tsv",
               "pins_allowlist": "tools/pins.txt", "notice": True,
               "licence_scan": ["src/*"], "size_exempt": ["gen/*"],
               "shellouts": {"count": ["src/*.rs"], "skip": ["src/*tests.rs"],
                             "kinds": "tools/kinds.tsv"}}

        def write(path: str, text: str) -> None:
            (root / path).parent.mkdir(parents=True, exist_ok=True)
            (root / path).write_text(text, encoding="utf-8")
            subprocess.run(["git", "-C", str(root), "add", path], check=True)

        a_rs = ('fn pods(m: &M, ns: &str) {{\n    // S9: kubectl get pods\n'
                '    m.run("kubectl", &["get", "pods", "-n", ns]);\n}}\n'
                '// INTERIM({}): the conductor\'s API, then gone\n'
                '#[cfg(test)]\nmod tests {{\n    fn t(m: &M) {{ m.run("helm", &["list"]); }}\n}}\n')
        write("src/a.rs", a_rs.format("v33"))
        write("src/a_tests.rs", 'run("helm", &["list"]);\n')
        write("tools/kinds.tsv", "# kind\treason\nkubectl get pods\tthe pods' state\n")
        write("tools/size.tsv", "# path\tlines\nsrc/big.py\t1600\n")
        write("src/big.py", "x\n" * 1600)
        write("tools/pins.txt", "")
        write("NOTICE", "n\n")
        write("Cargo.toml", '[dependencies]\nc = { git = "https://x/c", rev = "' + "a" * 40 + '" }\n')
        write(".github/workflows/ci.yml", "steps:\n  - uses: actions/checkout@v4\n")
        write("tools/interims.tsv", "")
        check_interims(root, cfg, write=True)
        subprocess.run(["git", "-C", str(root), "add", "-A"], check=True)

        expect("S4 holds on a later marker", check_interims(root, cfg, False) == [])
        expect("S9 holds on a named, listed kind; tests not counted", check_shellouts(root, cfg) == [])
        expect("S5 holds on a SHA and a version", check_pins(root, cfg) == [])
        expect("S10 holds", check_licences(root, cfg) == [])

        write("src/b.rs", "// INTERIM(v31a): due now\n// INTERIM(v40)\n")
        found = check_interims(root, cfg, False)
        expect("S4: a due marker fails", any("INTERIM(v31a) is due" in f for f in found))
        expect("S4: a marker with no reason fails", any("names no reason" in f for f in found))
        expect("S4: a stale register fails", any("is not the markers' register" in f for f in found))
        (root / "src/b.rs").unlink()
        subprocess.run(["git", "-C", str(root), "rm", "-q", "--cached", "src/b.rs"], check=True)

        def s9(name: str, text: str, wanted: str) -> None:
            write("src/c.rs", text)
            expect(f"S9: {name}", any(wanted in f for f in check_shellouts(root, cfg)))
            write("src/c.rs", "")

        s9("a call that names no kind fails", 'fn c(m: &M) { m.run("helm", &["list"]); }\n',
           "src/c.rs:1: this call names no kind")
        s9("a kind not listed fails", 'fn c(m: &M) {\n    // S9: helm list\n    m.run("helm", &["list"]);\n}\n',
           "`helm list` is not in tools/kinds.tsv")
        s9("a kind the code does not have fails",
           'fn c(m: &M) {\n    // S9: kubectl get pods\n    m.run("kubectl", &["get", "secrets"]);\n}\n',
           "`kubectl get pods`: pods is in no string")
        s9("a kind named by its singular fails",
           'fn c(m: &M) {\n    // S9: kubectl get pod\n    m.run("kubectl", &["get", "pod"]);\n}\n',
           "write `kubectl get pod` as `kubectl get pods`")
        s9("a helper's call names its kind",
           'fn kube(m: &M, args: &[&str]) -> S { m.run("kubectl", args) }\n'
           'fn c(m: &M) { kube(m, &["get", "secrets"]); }\n', "src/c.rs:2: this call of `kube` names no kind")
        s9("a helper's helper's call names its kind",
           'fn kube(m: &M, args: &[&str]) -> S { m.run("kubectl", args) }\n'
           'fn again(m: &M, args: &[&str]) -> S { kube(m, args) }\n'
           'fn c(m: &M) { again(m, &["get", "secrets"]); }\n', "src/c.rs:3: this call of `again`")
        s9("a helper given the resource names it at its call",
           'fn listed(m: &M, what: &str) -> S { m.run("kubectl", &["get", what, "-o", "json"]) }\n'
           'fn c(m: &M) { listed(m, "secrets"); }\n', "src/c.rs:2: this call of `listed`")
        s9("a closure's call names its kind",
           'fn c(m: &M) {\n    // S9: kubectl get pods\n    let k = |args: &[&str]| m.run("kubectl", args);\n'
           '    k(&["get", "secrets"]);\n}\n', "src/c.rs:4: this call of `k`")
        s9("a tool's name outside a call fails", 'const K: &str = "kubectl";\n', "outside a call")
        write("src/c.rs", 'fn listed(m: &M, what: &str) -> S { m.run("kubectl", &["get", what, "-o", "json"]) }\n'
                          'fn c(m: &M) {\n    // S9: kubectl get pods\n    listed(m, "pods");\n}\n')
        expect("S9: a helper's call that names its kind holds", check_shellouts(root, cfg) == [])
        write("src/c.rs", "")
        write("src/a.rs", "// INTERIM(v33): the conductor's API, then gone\n")
        expect("S9: a kind no longer called fails",
               any("`kubectl get pods` is no longer called" in f for f in check_shellouts(root, cfg)))
        write("src/a.rs", a_rs.format("v33"))
        write("tools/kinds.tsv", "kubectl get pod\tthe pods' state\n")
        expect("S9: a kind listed by its singular fails",
               any("listed as `kubectl get pods`" in f for f in check_shellouts(root, cfg)))
        write("tools/kinds.tsv", "# kind\treason\nkubectl get pods\tthe pods' state\n")

        write("Cargo.toml", '[dependencies]\nc = { git = "https://x/c", branch = "main" }\n'
                            'd = { path = "../d" }\n')
        write(".github/workflows/ci.yml", "steps:\n  - uses: o/a@main\n  - uses: actions/checkout@v4\n"
                                          "    with:\n      repository: o/b\n      ref: main\n")
        write("pyproject.toml", '[project]\ndependencies = ["m @ git+https://x/m@main"]\n')
        found = check_pins(root, cfg)
        expect("S5: a git branch fails", any("[dependencies] c" in f for f in found))
        expect("S5: a sibling checkout fails", any("sibling checkout" in f and "../d" in f for f in found))
        expect("S5: an action at a branch fails", any("uses o/a@main" in f for f in found))
        expect("S5: another repository checked out at a branch fails",
               any("checks out o/b at main" in f for f in found))
        expect("S5: a pyproject git dependency at a branch fails", any("pyproject.toml" in f for f in found))
        write("tools/pins.txt", "uses o/a@main # INTERIM(v33): o/a has no release yet\n"
                                "checks out o/b # no marker\n")
        found = check_pins(root, cfg)
        expect("S5: a listed exception with its marker is allowed",
               not any("uses o/a@main" in f for f in found))
        expect("S5: a listed exception with no marker fails", any("no `INTERIM" in f for f in found))
        write("Cargo.toml", "")
        write("pyproject.toml", "")
        write(".github/workflows/ci.yml", "")

        write("src/copied.py", "# SPDX-License-Identifier: AGPL-3.0-or-later\n")
        expect("S10: an AGPL file in an Apache repository fails",
               any("src/copied.py" in f for f in check_licences(root, cfg)))
        (root / "NOTICE").unlink()
        subprocess.run(["git", "-C", str(root), "rm", "-q", "--cached", "NOTICE"], check=True)
        expect("S10: a missing NOTICE fails", any("NOTICE" in f for f in check_licences(root, cfg)))
        write("NOTICE", "n\n")
        (root / "src/copied.py").unlink()
        subprocess.run(["git", "-C", str(root), "rm", "-q", "--cached", "src/copied.py"], check=True)

        cfg_notices = dict(cfg, notices_extra="tools/extra.tsv",
                           licence_lists=["deny.toml:licenses.allow", "tools/about.toml:accepted"])
        write("Cargo.lock", '[[package]]\nname = "c"\nversion = "1.0.0"\n')
        write("tools/c.NOTICE", "c\n")
        write("tools/extra.tsv", "# crate\tversion\tfile\twhat it is\nc\t1.0.0\ttools/c.NOTICE\tNOTICE\n")
        write("deny.toml", '[licenses]\nallow = ["MIT", "ISC"]\n')
        write("tools/about.toml", 'accepted = ["ISC", "MIT"]\n')
        expect("S10 holds on the notices' settings", check_licences(root, cfg_notices) == [])
        write("tools/extra.tsv", "c\t0.9.0\ttools/c.NOTICE\tNOTICE\nc\t1.0.0\ttools/gone.NOTICE\tNOTICE\n")
        found = check_licences(root, cfg_notices)
        expect("S10: an extra file for a crate version the lock does not hold fails",
               any("names c 0.9.0, which Cargo.lock does not hold" in f for f in found))
        expect("S10: an extra file that is not here fails", any("tools/gone.NOTICE, which is not here" in f
                                                                 for f in found))
        write("tools/about.toml", 'accepted = ["MIT", "BSD-3-Clause"]\n')
        expect("S10: an allow-list and an accepted list that differ fail",
               any("BSD-3-Clause, ISC differ" in f for f in check_licences(root, cfg_notices)))
        for path in ("Cargo.lock", "tools/c.NOTICE", "tools/extra.tsv", "deny.toml", "tools/about.toml"):
            (root / path).unlink()
            subprocess.run(["git", "-C", str(root), "rm", "-q", "--cached", path], check=True)

        env = ["-c", "user.name=t", "-c", "user.email=t@t"]
        write("tools/kinds.tsv", "kubectl get pods\tthe pods' state\nhelm list\t\n")
        subprocess.run(["git", *env, "-C", str(root), "commit", "-qm", "base"], check=True)
        write("tools/more.tsv", "")
        subprocess.run(["git", *env, "-C", str(root), "commit", "-qm", "empty"], check=True)
        cfg_new = dict(cfg, size_baseline="tools/new-size.tsv")
        write("tools/new-size.tsv", "src/big.py\t1700\n")
        subprocess.run(["git", *env, "-C", str(root), "commit", "-qm",
                        "start\n\nBaseline-Change: today's figures"], check=True)
        expect("a baseline new on the branch starts at today's figures",
               check_baselines(root, cfg_new, "HEAD~1") == [])
        write("tools/new-size.tsv", "src/big.py\t1800\n")
        subprocess.run(["git", *env, "-C", str(root), "commit", "-qm",
                        "grow\n\nBaseline-Change: grew"], check=True)
        expect("S2: a baseline entry may not rise, trailer or not",
               any("raises src/big.py to 1800" in f for f in check_baselines(root, cfg_new, "HEAD~1")))
        cfg_out = dict(cfg, output_baseline="tools/output.tsv")
        write("tools/output.tsv", "root_help_lines\t50\n")
        subprocess.run(["git", *env, "-C", str(root), "commit", "-qm",
                        "budget\n\nBaseline-Change: today's figures"], check=True)
        write("tools/output.tsv", "root_help_lines\t55\n")
        subprocess.run(["git", *env, "-C", str(root), "commit", "-qm",
                        "longer\n\nBaseline-Change: longer help"], check=True)
        expect("output: a figure of the output budget may not rise, trailer or not",
               any("raises root_help_lines to 55" in f for f in check_baselines(root, cfg_out, "HEAD~1")))
        write("tools/output.tsv", "root_help_lines\t45\n")
        subprocess.run(["git", *env, "-C", str(root), "commit", "-qm",
                        "shorter\n\nBaseline-Change: shorter help"], check=True)
        expect("output: a figure of the output budget may go down",
               check_baselines(root, cfg_out, "HEAD~1") == [])
        write("tools/kinds.tsv", "kubectl get pods\tthe pods' state\nhelm list\t\nhelm history\twhy\n")
        subprocess.run(["git", *env, "-C", str(root), "commit", "-qm", "add a kind"], check=True)
        found = check_baselines(root, cfg, "HEAD~1")
        expect("a baseline changed with no trailer fails", any("no `Baseline-Change:`" in f for f in found))
        expect("S9: a new kind without a trailer naming it fails",
               any("`helm history` is new in tools/kinds.tsv with no" in f for f in found))
        subprocess.run(["git", *env, "-C", str(root), "commit", "-q", "--amend", "-m",
                        "add a kind\n\nBaseline-Change: helm history, the release's revisions"], check=True)
        expect("S9: a new kind with its reason and a trailer naming it holds",
               check_baselines(root, cfg, "HEAD~1") == [])
        write("tools/kinds.tsv", "kubectl get pods\tthe pods' state\nhelm list\t\nhelm history\t\n")
        subprocess.run(["git", *env, "-C", str(root), "commit", "-q", "--amend", "-m",
                        "add a kind\n\nBaseline-Change: helm history"], check=True)
        found = check_baselines(root, cfg, "HEAD~1")
        expect("S9: a new kind with no reason fails, trailer or not",
               any("`helm history` is new and gives no reason" in f for f in found))
        expect("S9: the number of kinds with no reason may not rise",
               any("2 kinds with no reason, up from 1" in f for f in found))
        write("tools/kinds.tsv", "kubectl get pods\t\nhelm list\t\n")
        subprocess.run(["git", *env, "-C", str(root), "commit", "-q", "--amend", "-m",
                        "drop a reason\n\nBaseline-Change: kubectl get pods"], check=True)
        expect("S9: a reason taken away counts against the ratchet",
               any("2 kinds with no reason, up from 1" in f for f in check_baselines(root, cfg, "HEAD~1")))
        write("tools/kinds.tsv", "kubectl get pods\tthe pods' state\n")
        subprocess.run(["git", *env, "-C", str(root), "commit", "-q", "--amend", "-m",
                        "lower it\n\nBaseline-Change: helm list moved to the API"], check=True)
        expect("a kind removed, with its trailer, holds", check_baselines(root, cfg, "HEAD~1") == [])
        expect("a base that is not there fails rather than passing unread",
               any("not a commit here" in f for f in check_baselines(root, cfg, "origin/nowhere")))

        def move(version: str, message: str) -> None:
            write("src/a.rs", a_rs.format(version))
            check_interims(root, cfg, write=True)
            subprocess.run(["git", "-C", str(root), "add", "-A"], check=True)
            subprocess.run(["git", *env, "-C", str(root), "commit", "-qm", message], check=True)

        move("v34", "later")
        expect("S4: a marker moved to a later version with no trailer fails",
               any("INTERIM(v33) moved to INTERIM(v34)" in f for f in check_baselines(root, cfg, "HEAD~1")))
        subprocess.run(["git", *env, "-C", str(root), "commit", "-q", "--amend", "-m",
                        "later\n\nBaseline-Change: the size baseline, lowered"], check=True)
        expect("S4: a trailer that names no INTERIM marker does not cover a move",
               any("moved to INTERIM(v34)" in f for f in check_baselines(root, cfg, "HEAD~1")))
        subprocess.run(["git", *env, "-C", str(root), "commit", "-q", "--amend", "-m",
                        "later\n\nBaseline-Change: INTERIM(v40) to v41, on the product owner's word"],
                       check=True)
        expect("S4: a trailer naming another marker does not cover a move",
               any("moved to INTERIM(v34)" in f for f in check_baselines(root, cfg, "HEAD~1")))
        subprocess.run(["git", *env, "-C", str(root), "commit", "-q", "--amend", "-m",
                        "later\n\nBaseline-Change: INTERIM(v33) to v34, on the product owner's word"],
                       check=True)
        expect("S4: a marker moved with its trailer holds", check_baselines(root, cfg, "HEAD~1") == [])
        move("v32", "sooner")
        expect("S4: a marker brought sooner needs no trailer", check_baselines(root, cfg, "HEAD~1") == [])

        # S2 per change, and S7's trailer, each on a change of its own off `trunk`.
        subprocess.run(["git", "-C", str(root), "checkout", "-q", "-b", "trunk"], check=True)
        sized = dict(cfg, size_baseline="tools/size.tsv")

        def change(files: dict[str, str], message: str) -> None:
            subprocess.run(["git", "-C", str(root), "checkout", "-q", "-B", "change", "trunk"], check=True)
            for path, text in files.items():
                write(path, text)
            subprocess.run(["git", *env, "-C", str(root), "commit", "-qm", message], check=True)

        change({"src/small.py": "x\n"}, "a small change")
        expect("S2 is quiet on a change that grows nothing over the limit",
               check_size(root, sized, "trunk")[0] == [])
        change({"src/big.py": "x\n" * 1601}, "grow it")
        expect("S2: a listed file that grew with no trailer fails",
               any("grew from 1600 to 1601" in f for f in check_size(root, sized, "trunk")[0]))
        change({"src/big.py": "x\n" * 1601}, "grow it\n\nSize-Exception: src/big.py: one more case")
        expect("S2: a listed file that grew with a trailer naming it holds",
               check_size(root, sized, "trunk")[0] == [])
        expect("S2: a row the file has passed is noted", any("its row is 1600" in n for n in
                                                             check_size(root, sized, "trunk")[1]))
        change({"src/big.py": "x\n" * 1601, "src/other.py": "x\n"},
               "grow it\n\nSize-Exception: src/other.py: not the file that grew")
        found = check_size(root, sized, "trunk")[0]
        expect("S2: a trailer naming another file does not cover a growth",
               any("grew from 1600 to 1601" in f for f in found))
        expect("S2: a trailer naming an unlisted file fails", any("names src/other.py" in f for f in found))
        change({"src/big.py": "x\n" * 1601}, "grow it\n\nSize-Exception: src/big.py grows by one")
        expect("S2: a trailer in another form fails",
               any("is not `Size-Exception: <path>: <reason>`" in f for f in check_size(root, sized, "trunk")[0]))
        change({"src/new.py": "x\n" * 1501}, "a new file\n\nSize-Exception: src/new.py: big")
        expect("S2: a new file over the limit fails, trailer or not",
               any("src/new.py has 1501 lines" in f and "is new" in f for f in check_size(root, sized, "trunk")[0]))
        change({"src/a_tests.rs": "x\n" * 1501}, "cross it\n\nSize-Exception: src/a_tests.rs: crossed")
        expect("S2: a file crossing the limit has no trailer route",
               any("had 1 at the merge base" in f for f in check_size(root, sized, "trunk")[0]))
        write("gen/huge.py", "x\n" * 5000)
        subprocess.run(["git", *env, "-C", str(root), "commit", "-qm", "generated"], check=True)
        expect("S2: a generated file is exempt",
               not any("gen/huge.py" in f for f in check_size(root, sized, "trunk")[0]))
        expect("S2: a base that is not there fails rather than passing unread",
               any("not a commit here" in f for f in check_size(root, sized, "origin/nowhere")[0]))

        test_file = "src/a_tests.rs"
        change({test_file: "fn keeps_the_fill() {}\n"}, "fix\n\nFailing-First: src/a_tests.rs::keeps_the_fill")
        expect("S7: a fix naming its test, in a file it touches, holds",
               check_failing_first(root, "trunk", "fix-the-fill") == [])
        change({"src/c.rs": "// c\n"}, "fix, no line")
        expect("S7: a fix with no Failing-First line fails",
               any("is a fix" in f for f in check_failing_first(root, "trunk", "fix-the-fill")))
        expect("S7: a change that is not a fix needs no line",
               check_failing_first(root, "trunk", "the-fill") == [])
        change({test_file: "fn keeps_the_fill() {}\n"}, "fix\n\nFailing-First: src/a_tests.rs::no_such_test")
        expect("S7: a line naming a test that isn't there fails",
               any("holds no no_such_test" in f for f in check_failing_first(root, "trunk", "fix-x")))
        subprocess.run(["git", "-C", str(root), "checkout", "-q", "trunk"], check=True)
        write(test_file, "fn keeps_the_fill() {}\n")
        subprocess.run(["git", *env, "-C", str(root), "commit", "-qm", "the test, on trunk"], check=True)
        change({"src/c.rs": "// c2\n"}, "fix\n\nFailing-First: src/a_tests.rs::keeps_the_fill")
        expect("S7: a named test the change doesn't touch fails",
               any("does not touch src/a_tests.rs" in f for f in check_failing_first(root, "trunk", "fix-x")))
        change({test_file: "fn t() {}\n"},
               "fix\n\nFailing-First: coordinator-records/red/finding-1.log (t red at abc)")
        expect("S7: a line in the old free-text form fails",
               any("is not `Failing-First: <file>::<test name>`" in f
                   for f in check_failing_first(root, "trunk", "fix-x")))
        change({"tests/test_x.py": "class TestFill:\n    def test_kept(self): ...\n"},
               "fix\n\nFailing-First: tests/test_x.py::TestFill::test_kept[case-1]")
        expect("S7: a pytest id with its class and case holds",
               check_failing_first(root, "trunk", "fix-x") == [])

    for name in failed:
        print(f"FAIL  {name}", file=sys.stderr)
    if failed:
        print(f"code-structure self-test FAILED: {len(failed)} of {cases}", file=sys.stderr)
        return 1
    print(f"code-structure self-test OK: {cases} cases, each check red on its planted violation")
    return 0


def main(argv: list[str]) -> int:
    if argv[:1] == ["--self-test"]:
        return self_test()
    if not argv:
        print(__doc__, file=sys.stderr)
        return 2
    root = Path(__file__).resolve().parent.parent
    cfg = tomllib.loads((root / "tools" / "code-structure.toml").read_text(encoding="utf-8"))
    command = argv[0]
    if command == "interims":
        found = check_interims(root, cfg, write="--write" in argv)
    elif command == "pins":
        found = check_pins(root, cfg)
    elif command == "shellouts":
        found = check_shellouts(root, cfg)
    elif command == "size":
        if "--base" not in argv:
            return 2
        found, notes = check_size(root, cfg, argv[argv.index("--base") + 1])
        for note in notes:
            print(note)
    elif command == "failing-first":
        if "--base" not in argv:
            return 2
        found = check_failing_first(root, argv[argv.index("--base") + 1], branch_of(root))
    elif command == "licences":
        found = check_licences(root, cfg)
    elif command == "baselines":
        if "--base" not in argv:
            return 2
        found = check_baselines(root, cfg, argv[argv.index("--base") + 1])
    else:
        print(f"code-structure: no check {command!r}", file=sys.stderr)
        return 2
    for finding in found:
        print(finding, file=sys.stderr)
    if found:
        print(f"check-{command} FAILED: {len(found)} finding(s)", file=sys.stderr)
        return 1
    print(f"check-{command} OK")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
