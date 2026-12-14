"""Repository rule that discovers first-party Rust targets by reading BUILD files.

No Bazel-in-Bazel: this rule never executes Bazel, never evaluates ``.bzl``
files, and never evaluates the BUILD files it reads. It reads BUILD file bytes,
finds direct textual ``rust_library`` / ``rust_binary`` / ``rust_test`` /
``rust_proc_macro`` calls, and emits their canonical labels into
``targets.bzl``.

The scanner is deliberately conservative (see DR-001/DR-002 in the Phase 3
design repair): it is not a Starlark parser. It tracks parenthesis depth so
nested ``glob(...)`` / ``select(...)`` calls are tolerated, strips line comments
quote-aware, and reads the literal ``name = "..."`` at the rule's own attribute
level (paren depth 1).

Freshness is structural: every visited directory is read with
``readdir(watch = "yes")`` and every BUILD file is watched, so adding, editing,
or removing a Rust target invalidates the repository on the next build. The
repository is therefore not reproducible because it depends on the workspace
tree.
"""

_RULE_KINDS = [
    "rust_library",
    "rust_binary",
    "rust_test",
    "rust_proc_macro",
]

# Characters that may appear in a Starlark identifier. Used to reject
# ``crate_name`` / ``rust_library_extra`` style near-matches without relying on
# optional string methods.
_WORD_CHARS = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_"
_WS = " \t\r\n"


def _is_word_char(c):
    return c in _WORD_CHARS


def _strip_comments(text):
    """Remove ``#`` line comments, honoring single/double quoted strings."""
    out = []
    quote = ""
    escaped = False
    in_comment = False
    for i in range(len(text)):
        c = text[i]
        if in_comment:
            if c == "\n":
                in_comment = False
                out.append(c)
            continue
        if quote:
            out.append(c)
            if escaped:
                escaped = False
            elif c == "\\":
                escaped = True
            elif c == quote:
                quote = ""
            continue
        if c == '"' or c == "'":
            quote = c
            out.append(c)
        elif c == "#":
            in_comment = True
        else:
            out.append(c)
    return "".join(out)


def _paren_delta(line):
    """Net ``(`` minus ``)`` on one line, ignoring parentheses inside strings."""
    delta = 0
    quote = ""
    escaped = False
    for i in range(len(line)):
        c = line[i]
        if quote:
            if escaped:
                escaped = False
            elif c == "\\":
                escaped = True
            elif c == quote:
                quote = ""
            continue
        if c == '"' or c == "'":
            quote = c
        elif c == "(":
            delta += 1
        elif c == ")":
            delta -= 1
    return delta


def _match_rule_start(line):
    """Return the rule kind if the stripped line starts a direct rule call."""
    s = line.strip()
    for kind in _RULE_KINDS:
        if not s.startswith(kind):
            continue
        rest = s[len(kind):]
        j = 0
        for k in range(len(rest)):
            c = rest[k]
            if c == " " or c == "\t":
                j += 1
            else:
                break
        if j < len(rest) and rest[j] == "(":
            return kind
    return None


def _skip_ws(s, pos):
    result = pos
    for i in range(pos, len(s)):
        if s[i] in _WS:
            result = i + 1
        else:
            break
    return result


def _prev_significant(s, pos):
    """Last non-whitespace character before ``pos`` ("" if none)."""
    for i in range(pos - 1, -1, -1):
        if s[i] in _WS:
            continue
        return s[i]
    return ""


def _extract_name(block):
    """Return the literal ``name = "..."`` value at paren depth 1, else None."""
    depth = 0
    quote = ""
    escaped = False
    n = len(block)
    for i in range(n):
        c = block[i]
        if quote:
            if escaped:
                escaped = False
            elif c == "\\":
                escaped = True
            elif c == quote:
                quote = ""
            continue
        if c == '"' or c == "'":
            quote = c
            continue
        if c == "(":
            depth += 1
            continue
        if c == ")":
            depth -= 1
            continue
        if depth == 1 and c == "n" and block[i:i + 4] == "name":
            # An attribute name must follow the opening paren, a comma, or the
            # start of the block. This rejects ``crate_name`` and ``foo.name``.
            prev = _prev_significant(block, i)
            after = ""
            if i + 4 < n:
                after = block[i + 4]
            if (prev == "" or prev == "(" or prev == ",") and (after == "" or not _is_word_char(after)):
                j = _skip_ws(block, i + 4)
                if j < n and block[j] == "=":
                    j = _skip_ws(block, j + 1)
                    if j < n and (block[j] == '"' or block[j] == "'"):
                        q = block[j]
                        value = ""
                        esc = False
                        for k in range(j + 1, n):
                            ck = block[k]
                            if esc:
                                value += ck
                                esc = False
                            elif ck == "\\":
                                esc = True
                            elif ck == q:
                                return value
                            else:
                                value += ck
    return None


def _scan_build(rel, text):
    """Return ``[(kind, name, line)]`` for each direct rust rule in a BUILD file."""
    cleaned = _strip_comments(text)
    lines = cleaned.split("\n")
    found = []
    depth = 0
    block = ""
    kind = None
    start_line = 0
    for idx in range(len(lines)):
        line = lines[idx]
        if depth == 0:
            matched = _match_rule_start(line)
            if matched == None:
                continue
            kind = matched
            start_line = idx + 1
            block = line
            depth = _paren_delta(line)
        else:
            block += "\n" + line
            depth += _paren_delta(line)
        if depth == 0:
            name = _extract_name(block)
            if name == None:
                fail("%s:%d: rust rule block ended without a literal name" % (rel, start_line))
            found.append((kind, name, start_line))
            block = ""
            kind = None
    if depth != 0:
        fail("%s:%d: rust rule block did not close before end of file" % (rel, start_line))
    return found


def _package_prefix(rel):
    # rel is the path of the BUILD file relative to the workspace root.
    directory = ""
    slash = rel.rfind("/")
    if slash >= 0:
        directory = rel[:slash]
    if directory == "":
        return "//"
    return "//" + directory


def _impl(rctx):
    root = rctx.workspace_root
    root_s = str(root)
    build_files = []
    seen = {}
    dirs = [root]
    for _ in range(200):
        if not dirs:
            break
        nxt = []
        for p in dirs:
            for c in p.readdir(watch = "yes"):
                n = c.basename
                if n.startswith("bazel-") or n.startswith(".") or n == "node_modules":
                    continue
                s = str(c)
                if s in seen:
                    continue
                seen[s] = True
                if c.is_dir:
                    nxt.append(c)
                elif n == "BUILD.bazel" or n == "BUILD":
                    build_files.append(s)
        dirs = nxt

    targets = {}
    for source in sorted(build_files):
        rctx.watch(source)
        rel = source[len(root_s) + 1:]
        prefix = _package_prefix(rel)
        for kind, name, _line in _scan_build(rel, rctx.read(source)):
            label = prefix + ":" + name
            if label in targets and targets[label] != kind:
                fail("%s: target %s declared as both %s and %s" % (rel, label, targets[label], kind))
            targets[label] = kind

    labels = sorted(targets.keys())
    target_lines = ["TARGETS = ["]
    for label in labels:
        target_lines.append('    "%s",' % label)
    target_lines.append("]")
    kind_lines = ["KINDS = ["]
    for label in labels:
        kind_lines.append('    ("%s", "%s"),' % (label, targets[label]))
    kind_lines.append("]")
    rctx.file("targets.bzl", "\n".join(target_lines + kind_lines) + "\n")
    rctx.file("BUILD.bazel", 'exports_files(["targets.bzl"])\n')
    return rctx.repo_metadata()


rust_no_comments_targets = repository_rule(implementation = _impl)
