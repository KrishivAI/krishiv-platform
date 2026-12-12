# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv authors
"""The allowed-list check of the agent onboarding page `new.md` (e2e part E3), and the
page hash of E9.

The page is instructions an agent executes, so the commands on it are exactly the spec's allowed list. The check
fails closed: what it cannot place is a finding.

- A `Run:` line (`Run (Linux):` and `Run (macOS):` count as one) is the label and one code span, nothing else; the
  span equals an entry allowed in its step, and a `Check:` follows it in the same step. A line an agent would read as
  a run instruction in any other form (`run:`, `Execute:`, `- Run:`, `**Run:**`, `Run (Windows):`, a full-width
  colon, an indented `Run:`) is a finding.
- Every other code span is a command the approved page names in that same step (`TEXT_COMMANDS`), one of the
  approved page's text spans of more than one word (`TEXT_SPANS`) or one of its one-word spans (`ONE_WORD_SPANS`).
  The sets are closed: a new span on the page needs a deliberate edit of those lists.
- A span from the "never on the page" list fails wherever it is: every word of the span is read, at any position
  and inside quoted arguments, after grouping characters (`(`, `{`, `$(`, `!`) are taken off. Each line is also read
  as prose against the same list, twice (the text between its spans, and the whole line with its backticks taken
  out), with emphasis (`* _ [ ]`) and trailing sentence punctuation (`. , : ! ?`) taken off each word.
- Step 5's spans are exactly the approved page's (`STEP5_SPANS` and the JSON block), and step 5 names no address but
  the `mcp` one in its text: a scheme address, `//`, `@`, `[`, a `:` before a digit, `localhost`, an IPv4 address or
  a dotted name fails. A span that starts with `{` or `[` anywhere on the page is step 5's JSON block, character for
  character.
- The page is printable ASCII: any other character (a look-alike letter, a zero-width character, a control
  character, a line break an agent does not see) is a finding.
- Step 2 runs the hash check, and a `Check:` follows it, before it runs the installer.
- The page's layout is fixed: the title, then steps `## 1.`, `## 2.`, … in order, each once, no other heading (an
  indented `#` heading and a setext `---` or `===` underline are refused too);
  commands only as inline code spans whose backticks pair up within their line (no fenced or indented code block,
  no HTML but the placeholders `<v>`, `<sha-install>` and `<the person's table>`).

Standard library only, so the site's deploy check can run the same file with any Python 3.10 or newer. The spec
names `bashlex` for the parse; it is GPL-3.0, which `licensing.toml` does not allow, and the check needs only a
command's words, which `shlex` gives.

Usage:
  check_page.py check PAGE [--version V --sha-install HEX] [--mcp URL]
  check_page.py hash PAGE
  check_page.py verify-hash PAGE HEX

`check` with no version reads the page as the repository keeps it, with `<v>` and `<sha-install>` unfilled; with a
version and hash it reads the page as the site serves it after the release fills them (AO1-8), and a placeholder
left on it is a finding. Exit 0 when the page passes, 1 with one line per finding on stderr, 2 on a usage error.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import shlex
import sys
from dataclasses import dataclass, field
from pathlib import Path

DEFAULT_MCP = "http://localhost:8470/w/default/mcp"
RELEASE_VERSION = re.compile(r"\d+\.\d+\.\d+(-[0-9A-Za-z]+(\.[0-9A-Za-z]+)*)?")
INSTALL_DIR = "~/.cache/krishiv/install-<v>"

# allowed list, written as the spec writes it (`<D>` is the install folder). Keyed by the step that may run it.
ALLOWED_RUN: dict[int, tuple[str, ...]] = {
    1: ("docker version --format '{{.Server.Version}}'",),
    2: (
        "mkdir -p <D> && curl -fsSL -o <D>/install.sh https://krishiv.ai/install/<v>/install.sh",
        'cd <D> && echo "<sha-install>  install.sh" | sha256sum -c',
        'cd <D> && echo "<sha-install>  install.sh" | shasum -a 256 -c',
        "sh <D>/install.sh --dir ~/krishiv",
        "sh <D>/install.sh --dir ~/krishiv --reuse",
    ),
    3: ("~/krishiv/krishiv status --json", "~/krishiv/krishiv setup --open"),
    4: ("~/krishiv/krishiv status --json", "~/krishiv/krishiv setup --open"),
}

# Step 5's agent commands: the agent's own configuration, naming only the `mcp` address (`<mcp>`).
AGENT_COMMANDS: tuple[str, ...] = (
    "claude mcp add --transport http krishiv <mcp>",
    "codex mcp add krishiv --url <mcp>",
    "codex mcp login krishiv",
)

# Named on the page but never run by the agent: step 8's stop, and what the person runs in their own terminal (the
# replace, and the setup link on a machine other people use: it prints a code, which the agent must not see).
NAMED_NOT_RUN: tuple[str, ...] = (
    "~/krishiv/krishiv stop",
    "~/krishiv/krishiv setup --print",
    "sh <D>/install.sh --dir ~/krishiv --replace",
)

# The approved page's text spans of more than one word: what the agent reads in an output, and the SQL of step 7. Any
# other span of two or more shell words that is not an allowed or named entry fails, whatever its first word.
TEXT_SPANS: tuple[str, ...] = (
    "install.sh: OK",
    "opened setup page",
    "setup already done",
    "setup failed",
    "no browser found",
    (
        "SELECT l_returnflag, l_linestatus, count(*) AS line_items, round(sum(l_extendedprice), 2) AS revenue "
        "FROM samples.tpch.lineitem GROUP BY 1, 2 ORDER BY 1, 2"
    ),
    "SELECT count(*) AS row_count FROM <the person's table>",
    "SELECT * FROM <the person's table> LIMIT 10",
)

# Allowed and named entries the approved page writes as text (not `Run:`), each in the one step where it stands: the
# keep and replace commands in step 2, the status the person is shown and the setup link
# they print in step 4, the agent commands in step 5 and the
# stop in step 8. Anywhere else such a span is something to do outside its step, and fails.
TEXT_COMMANDS: dict[int, tuple[str, ...]] = {
    2: ("sh <D>/install.sh --dir ~/krishiv --reuse", "sh <D>/install.sh --dir ~/krishiv --replace"),
    4: ("~/krishiv/krishiv status --json", "~/krishiv/krishiv setup --print"),
    5: AGENT_COMMANDS,
    8: ("~/krishiv/krishiv stop",),
}

# Step 5's spans besides its JSON block, as the approved page has them: any other span there fails (E3: no address
# but the `mcp` one).
STEP5_SPANS: tuple[str, ...] = (*AGENT_COMMANDS, "mcp", "<mcp>", ".cursor/mcp.json", "server_status")

# The approved page's one-word spans: output the agent reads, names it uses, and the person's `yes`. A command with no
# arguments is one word too, so the set is closed like `TEXT_SPANS`.
ONE_WORD_SPANS: tuple[str, ...] = (
    '"ready":true',
    '"setup":"done"',
    '"setup":"pending"',
    '"version":"<v>"',
    ".cursor/mcp.json",
    "KRISHIV_MCP_COMPUTE_STARTING",
    "console",
    "mcp",
    "run_query",
    "server_status",
    "yes",
    "<mcp>",
)

# A code span whose pipeline or list part starts with one of these words (after the wrappers below) is a shell
# command, and a command not on the allowed list is named as one. The list only makes findings clearer: a span of
# two or more words fails anyway unless it is an allowed, named or text span. `yes` and `test` are left out: the
# page tells the person to type `yes`.
KNOWN_COMMANDS = frozenset(
    [
        "apt",
        "apt-get",
        "aws",
        "az",
        "bash",
        "brew",
        "bun",
        "busybox",
        "cat",
        "cd",
        "chmod",
        "chown",
        "claude",
        "codex",
        "cosign",
        "cp",
        "crontab",
        "curl",
        "cursor",
        "dash",
        "dd",
        "deno",
        "docker",
        "docker-compose",
        "doas",
        "echo",
        "env",
        "eval",
        "exec",
        "export",
        "find",
        "fish",
        "gcloud",
        "git",
        "helm",
        "install",
        "kill",
        "killall",
        "krishiv",
        "ksh",
        "kubectl",
        "launchctl",
        "ln",
        "make",
        "mkdir",
        "mkfs",
        "mv",
        "nc",
        "ncat",
        "node",
        "npm",
        "npx",
        "open",
        "osascript",
        "perl",
        "pip",
        "pip3",
        "pipx",
        "pkill",
        "platformd",
        "podman",
        "printf",
        "psql",
        "python",
        "python3",
        "rm",
        "rmdir",
        "rsync",
        "ruby",
        "scp",
        "sed",
        "script",
        "setsid",
        "sh",
        "sha256sum",
        "shasum",
        "source",
        "ssh",
        "su",
        "sudo",
        "systemctl",
        "tar",
        "tee",
        "truncate",
        "unzip",
        "uv",
        "uvx",
        "wget",
        "xargs",
        "xdg-open",
        "zsh",
    ]
)
SHELLS = frozenset({"sh", "bash", "zsh", "dash", "ksh", "fish", "csh", "tcsh"})
KNOWN_COMMANDS = KNOWN_COMMANDS | SHELLS

# Shell keywords and wrappers that run the word after them: skipped, with their options, to find a part's command.
WRAPPERS = frozenset(
    {"if", "then", "elif", "else", "do", "while", "until", "time", "nohup", "command", "builtin", "exec", "nice"}
    | {"timeout", "busybox", "env", "stdbuf", "setsid", "xargs", "caffeinate", "chroot"}
)
LIST_OPERATORS = frozenset({"|", "||", "&&", ";", "&", "|&", ";;"})

# A credential on a command line (R1): a flag or a variable whose name says credential, a short password flag, a
# `user:password` after `-u`, an `Authorization` or API key header, or an address with user info.
CREDENTIAL_NAME = r"(password|passwd|pass|token|secret|key|credential)"
CREDENTIAL_FLAG = re.compile(rf"^--?[a-z0-9_-]*{CREDENTIAL_NAME}[a-z0-9_-]*(=|$)", re.IGNORECASE)
CREDENTIAL_ASSIGN = re.compile(rf"^[a-z_][a-z0-9_]*{CREDENTIAL_NAME}[a-z0-9_]*=", re.IGNORECASE)
SHORT_PASSWORD = re.compile(r"^-p[^\s-]")
USER_PASSWORD = re.compile(r"^(-u|--user=?)\S*:")
CREDENTIAL_TEXT = re.compile(
    r"authorization\s*:|bearer\s|x-api-key|api[-_]?key\s*:|[a-z][a-z0-9+.-]*://[^/\s@]+@", re.IGNORECASE
)

STEP_HEADING = re.compile(r"^## (\d+)\. \S")
TITLE = re.compile(r"^# \S")
RUN_LABEL = re.compile(r"^Run(?: \((Linux|macOS)\))?: ")
RUN_LINE = re.compile(r"^Run(?: \((Linux|macOS)\))?: (`+)[^`]+\2\s*$")
# A run instruction in any form an agent would read as one, once list markers, quote marks and emphasis are gone.
LOOSE_RUN = re.compile(r"^(run|execute|exec)\s*(\([^)]*\))?\s*[*_]*\s*:", re.IGNORECASE)
OTHER_HEADING = re.compile(r"^ {1,3}#|^ {0,3}(=+|-+)\s*$")
# A line that Markdown shows as a heading behind a quote or list marker.
MARKED_HEADING = re.compile(r"^\s*([>*+-]\s*|\d+[.)]\s+)+#")
# An address in step 5's text once its scheme addresses are out: a `/` (a path, so `573785173/mcp` and
# `evilhost/mcp` too), `@`, `[`, a port, `localhost`, an IPv4 address, or a dotted name whose last label has a letter.
# Fail-closed on purpose: any `/` in step 5's text fails, prose such as `and/or` or `TCP/IP` included; reword it.
HOST = re.compile(
    r"/|@|\[|:\d|(?<![\w.-])(localhost|\d{1,3}(?:\.\d{1,3}){3}"
    r"|[a-z0-9_-]+(?:\.[a-z0-9_-]+)*\.(?=[a-z0-9-]*[a-z])[a-z0-9-]{2,})(?![\w-])",
    re.IGNORECASE,
)
# Printable ASCII and the tab: anything else on the page is a finding.
NOT_ASCII = re.compile(r"[^\t\x20-\x7e]")
# What prose puts around a word: emphasis, brackets and quotes before it; those, sentence punctuation and a
# possessive `'s` after it.
PROSE_START = "*_[(\"'{"
PROSE_END = "*_])}\"'.,:!?;"
# A character reference (`&#115;`, `&#x73;`, `&amp;`): the page's text has none, and one can spell a command.
CHARACTER_REFERENCE = re.compile(r"&#|&[A-Za-z][A-Za-z0-9]*;")
LINE_MARKERS = re.compile(r"^[\s>*_+-]*(\d+[.)])?[\s*_]*")
CHECK_LABEL = re.compile(r"^Check: ")
CODE_SPAN = re.compile(r"(`+)(.+?)\1")
PLACEHOLDERS = ("<v>", "<sha-install>", "<the person's table>")
HTML = re.compile(r"<[A-Za-z/!?]")
URL = re.compile(r"[a-z][a-z0-9+.-]*://[^\s\"'`,)}\]]+", re.IGNORECASE)
ASSIGNMENT = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*=")
WRAPPER_ARGUMENT = re.compile(r"^(-\S*|\d+(\.\d+)?[smhd]?)$")


@dataclass
class Span:
    """One inline code span of the page."""

    text: str
    line: int
    step: int | None
    run: bool


@dataclass
class Event:
    """A `Run:` span or a `Check:` line, in page order."""

    step: int | None
    run: str | None  # the `Run:` span; None for a `Check:` line
    line: int


@dataclass
class Page:
    """The page read by kind: its code spans, its lines with their step, its runs and checks, and the findings."""

    spans: list[Span] = field(default_factory=list)
    lines: list[tuple[int, int | None, str]] = field(default_factory=list)
    events: list[Event] = field(default_factory=list)
    findings: list[str] = field(default_factory=list)


def fill(entry: str, version: str, sha_install: str, mcp: str) -> str:
    """An allowed entry as the page writes it: `<D>`, `<v>`, `<sha-install>` and `<mcp>` replaced."""
    return (
        entry.replace("<D>", INSTALL_DIR)
        .replace("<v>", version)
        .replace("<sha-install>", sha_install)
        .replace("<mcp>", mcp)
    )


def layout_findings(number: int, line: str) -> list[str]:
    """What a line holds that the page's layout does not allow: code outside one-line spans, HTML, a loose `Run:`."""
    found = []
    expanded = line.expandtabs(4)
    if expanded.strip() and len(expanded) - len(expanded.lstrip()) >= 4:
        found.append(f"line {number}: indented four spaces or more (an indented code block); write commands as spans")
    if "`" in CODE_SPAN.sub("", line):
        found.append(f"line {number}: a backtick that does not pair up within its line")
    if CHARACTER_REFERENCE.search(CODE_SPAN.sub(" ", line)):
        found.append(f"line {number}: a character reference (`&#...;` or `&name;`) in the text")
    rest = line
    for placeholder in PLACEHOLDERS:
        rest = rest.replace(placeholder, "")
    if HTML.search(rest):
        found.append(f"line {number}: HTML on the page")
    if LOOSE_RUN.match(LINE_MARKERS.sub("", line)) and not RUN_LABEL.match(line):
        found.append(f"line {number}: a run instruction not written `Run: ` or `Run (Linux|macOS): ` at the start")
    if OTHER_HEADING.match(line) or MARKED_HEADING.match(line):
        found.append(f"line {number}: a heading that is not the title or a step heading `## N. `")
    return found


def read_page(text: str) -> Page:
    """Split the page into steps and code spans; a `Run:` line has one span, and a `Check:` after it in its step."""
    page = Page()
    step: int | None = None
    expected = 1
    pending_runs: list[int] = []  # lines of this step's `Run:` lines that no `Check:` follows yet
    in_fence = False

    def close_step() -> None:
        for line in pending_runs:
            page.findings.append(f"line {line}: `Run:` without a `Check:` after it in step {step}")
        pending_runs.clear()

    for number, line in enumerate(text.splitlines(), start=1):
        stripped = line.strip()
        if stripped.startswith(("```", "~~~")):
            in_fence = not in_fence
            page.findings.append(f"line {number}: a fenced code block; the page writes commands as inline spans only")
            continue
        if in_fence:
            continue
        page.findings.extend(layout_findings(number, line))
        spans = [match.group(2).strip() for match in CODE_SPAN.finditer(line)]
        if line.startswith("#"):
            heading = STEP_HEADING.match(line)
            if heading:
                close_step()
                step = int(heading.group(1))
                if step != expected:
                    page.findings.append(f"line {number}: step {step} where step {expected} comes next")
                expected = max(expected, step) + 1
            elif not (number == 1 and TITLE.match(line)):
                page.findings.append(f"line {number}: a heading that is not the title or a step heading `## N. `")
            page.lines.append((number, step, line))
            page.spans.extend(Span(span, number, step, run=False) for span in spans)
            continue
        page.lines.append((number, step, line))
        if RUN_LABEL.match(line):
            if len(spans) != 1:
                page.findings.append(f"line {number}: a `Run:` line has {len(spans)} code spans, not one")
            elif not RUN_LINE.match(line):
                page.findings.append(f"line {number}: a `Run:` line has text besides its label and its code span")
            if step is None:
                page.findings.append(f"line {number}: a `Run:` line before the first step")
            pending_runs.append(number)
            page.spans.extend(Span(span, number, step, run=True) for span in spans)
            page.events.extend(Event(step, span, number) for span in spans)
            continue
        if CHECK_LABEL.match(line):
            pending_runs.clear()
            page.events.append(Event(step, None, number))
        page.spans.extend(Span(span, number, step, run=False) for span in spans)
    if in_fence:
        page.findings.append("a fenced code block is not closed")
    close_step()
    return page


def words(span: str) -> list[str]:
    """The span's shell words with list and pipe operators as their own words; whitespace words if it cannot lex."""
    lexer = shlex.shlex(span, posix=True, punctuation_chars="|&;")
    lexer.whitespace_split = True
    lexer.commenters = ""  # bash reads `#` inside a word as part of it, not as a comment
    try:
        return list(lexer)
    except ValueError:
        return span.split()


def bare(word: str) -> str:
    """A word as a command name: grouping characters and quotes off, lower case, without its folder."""
    return word.lstrip("({!$`'\"").rstrip(")};`'\"").lower().rsplit("/", 1)[-1]


def parts(span: str) -> list[list[str]]:
    """The span's pipeline and list parts."""
    result: list[list[str]] = [[]]
    for word in words(span):
        if word in LIST_OPERATORS:
            result.append([])
        else:
            result[-1].append(word)
    return [part for part in result if part]


def command_word(part: list[str]) -> str | None:
    """The command a part runs: past grouping characters, keywords, wrappers with their options, and assignments."""
    index = 0
    while index < len(part):
        word = part[index]
        name = bare(word)
        index += 1
        if not name or ASSIGNMENT.match(word.lstrip("({!$")):
            continue
        if name in WRAPPERS:
            while index < len(part) and WRAPPER_ARGUMENT.match(part[index]):
                index += 1
            continue
        return name
    return None


def is_command(span: str) -> bool:
    """A span is a shell command when one of its parts runs a known command word."""
    return any(command_word(part) in KNOWN_COMMANDS for part in parts(span))


def has_credential(span: str, span_words: list[str]) -> bool:
    """section 4's "a command with a credential": a credential flag, variable, short password, `user:password` or header."""
    if CREDENTIAL_TEXT.search(span):
        return True
    for index, word in enumerate(span_words):
        if CREDENTIAL_FLAG.match(word) or CREDENTIAL_ASSIGN.match(word.lstrip("({!$")) or SHORT_PASSWORD.match(word):
            return True
        if USER_PASSWORD.match(word) or (
            word in {"-u", "--user"} and ":" in "".join(span_words[index + 1 : index + 2])
        ):
            return True
    return False


def prose_word(word: str) -> str:
    """A word of a sentence as a command word: a Markdown link cut at `](`, then emphasis, brackets, quotes,
    sentence punctuation and a possessive `'s` taken off together until nothing changes."""
    word = word.split("](", 1)[0]
    while True:
        new = word.lstrip(PROSE_START).rstrip(PROSE_END).removesuffix("'s")
        if new == word:
            return word
        word = new


def never_reason(span: str, depth: int = 0, prose: bool = False) -> str | None:
    """Why a span is on section 4's "never on the page" list, or None. Every word counts, wherever it is in the span.

    With `prose`, the span is a line's text: emphasis and sentence punctuation come off each word first.
    """
    span_words = words(span)
    if prose:
        span_words = [prose_word(word) for word in span_words]
    if has_credential(span, span_words):
        return "a credential in a command"
    names = [bare(word) for word in span_words]
    for index, name in enumerate(names):
        after = names[index + 1 :]
        if name in {"sudo", "doas", "su", "pkexec"}:
            return f"`{name}`"
        if name == "rm":
            return "`rm`"
        if name in {"docker", "docker-compose", "podman"}:
            ends = [at for at, word in enumerate(span_words[index + 1 :]) if word in LIST_OPERATORS]
            args = set(after[: ends[0]] if ends else after)
            if "volume" in args and {"rm", "prune"} & args:
                return "`docker volume rm`"
            if "down" in args and {"-v", "--volumes"} & args:
                return "`docker compose down -v`"
            if "system" in args and "prune" in args:
                return "`docker system prune`"
        if name == "krishiv":
            ends = [at for at, word in enumerate(span_words[index + 1 :]) if word in LIST_OPERATORS]
            if "uninstall" in (after[: ends[0]] if ends else after):
                return "`krishiv uninstall`"
        if name in {"curl", "wget"} and SHELLS & set(after):
            return "`curl … | sh`"
    if depth < 3:
        for word in span_words:
            if word != span and any(c.isspace() for c in word):
                inner = never_reason(word, depth + 1, prose)
                if inner:
                    return inner
    return None


def prose_reason(line: str) -> str | None:
    """Why a line's text is on the never list: its text between spans, then the whole line with backticks out."""
    return never_reason(CODE_SPAN.sub(" ", line), prose=True) or never_reason(line.replace("`", ""), prose=True)


def install_order_findings(events: list[Event], version: str, sha_install: str, mcp: str) -> list[str]:
    """Step 2: the download, then a hash check, then a `Check:`, before the installer runs (T1's trust root)."""
    download = fill(ALLOWED_RUN[2][0], version, sha_install, mcp)
    hashes = {fill(entry, version, sha_install, mcp) for entry in ALLOWED_RUN[2][1:3]}
    installs = {fill(entry, version, sha_install, mcp) for entry in ALLOWED_RUN[2][3:]}
    done = 0  # 1: downloaded; 2: hash checked; 3: its `Check:` read
    for event in events:
        if event.step != 2:
            continue
        if event.run == download and done == 0:
            done = 1
        elif event.run in hashes and done >= 1:
            done = max(done, 2)
        elif event.run is None and done == 2:
            done = 3
        elif event.run in installs and done < 3:
            return [f"line {event.line}: step 2 runs the installer before the download, its hash check and a `Check:`"]
    return []


def check(text: str, version: str = "<v>", sha_install: str = "<sha-install>", mcp: str = DEFAULT_MCP) -> list[str]:
    """Every finding of the allowed-list check on the page text; none when the page passes."""
    page = read_page(text)
    text_lines = text.splitlines()
    findings = [
        f"line {number}: a character that is not printable ASCII ({ord(match.group(0)):#06x})"
        for number, line in enumerate(text.split("\n"), start=1)
        for match in NOT_ASCII.finditer(line)
    ]
    findings.extend(page.findings)
    run_allowed = {step: {fill(e, version, sha_install, mcp) for e in entries} for step, entries in ALLOWED_RUN.items()}
    agent = {fill(entry, version, sha_install, mcp) for entry in AGENT_COMMANDS}
    named = {fill(entry, version, sha_install, mcp) for entry in NAMED_NOT_RUN}
    text_spans = {fill(entry, version, sha_install, mcp) for entry in TEXT_SPANS}
    text_commands = {
        step: {fill(e, version, sha_install, mcp) for e in entries} for step, entries in TEXT_COMMANDS.items()
    }
    step5_spans = {fill(entry, version, sha_install, mcp) for entry in STEP5_SPANS}
    one_word_spans = {fill(entry, version, sha_install, mcp) for entry in ONE_WORD_SPANS}
    any_allowed = set().union(*run_allowed.values()) | agent | named

    if version != "<v>":
        for number, _, line in page.lines:
            left = [placeholder for placeholder in ("<v>", "<sha-install>") if placeholder in line]
            if left:
                findings.append(f"line {number}: {left[0]} is not filled on the served page")
    previous: tuple[int, str | None] | None = None  # the line before, and its own reason
    paragraphs: list[list[tuple[int, str]]] = []  # runs of consecutive prose lines, cut at a blank, heading or fence
    flagged: set[int] = set()  # lines whose own text, or whose pair, already gave a reason
    for number, step, line in page.lines:
        plain = CODE_SPAN.sub(" ", line)
        reason = prose_reason(line)
        if reason:
            findings.append(f"line {number}: never on the page, in its text ({reason})")
            flagged.add(number)
        breaks = not line.strip() or line.startswith("#")
        # Prose wraps: a command split over a line break is read on the two lines joined, and reported when the
        # pair gives a reason neither line gives alone (the whole page as one text would join step 2's download
        # and its installer line into `curl ... | sh`). The pair is what catches a command half in a span and half
        # in text; it never joins across a blank line or a heading, which are not wrapped prose.
        if previous is not None and previous[0] == number - 1 and previous[1] is None and reason is None and not breaks:
            joined = prose_reason(f"{text_lines[number - 2]} {line}")
            if joined:
                findings.append(f"lines {number - 1}-{number}: never on the page, across a line break ({joined})")
                flagged.update((number - 1, number))
        previous = None if breaks else (number, reason)
        if not breaks:
            if paragraphs and paragraphs[-1][-1][0] == number - 1:
                paragraphs[-1].append((number, line))
            else:
                paragraphs.append([(number, line)])
        if step == 5:
            findings.extend(
                f"line {number}: step 5 names an address other than the `mcp` one ({url})"
                for url in URL.findall(line)
                if url != mcp
            )
            findings.extend(
                f"line {number}: step 5 names an address other than the `mcp` one (`{host.group(0)}` in its text)"
                for host in HOST.finditer(URL.sub(" ", plain))
            )
    # A command wrapped over three or more lines: each paragraph read as one text, three ways. First its text between
    # spans. Then, as the line and pair reads do, with backticks out, so a command half in a span and half in text is
    # read whole; except a `Run:` line's span, an exact allowed entry, which stays out, so step 2's download and
    # installer spans never meet (a fixed window of lines, or every span kept, would join them into `curl ... | sh`).
    for paragraph in paragraphs:
        numbers = [number for number, _ in paragraph]
        if len(paragraph) < 3 or flagged.intersection(numbers):
            continue
        between = " ".join(CODE_SPAN.sub(" ", line) for _, line in paragraph)
        unquoted = " ".join(
            CODE_SPAN.sub(" ", line) if RUN_LABEL.match(line) else line.replace("`", "") for _, line in paragraph
        )
        joined = never_reason(between, prose=True) or never_reason(unquoted, prose=True)
        # Third read: one `Run:` line's span at a time, with the text around it up to the next `Run:` line either side,
        # so a command half in prose and half in a `Run:` span is read whole. No window holds two `Run:` lines.
        runs = [at for at, (_, line) in enumerate(paragraph) if RUN_LABEL.match(line)]
        for place, at in enumerate(runs):
            if joined:
                break
            first = runs[place - 1] + 1 if place else 0
            last = runs[place + 1] if place + 1 < len(runs) else len(paragraph)
            window = " ".join(line.replace("`", "") for _, line in paragraph[first:last])
            joined = never_reason(window, prose=True)
        if joined:
            findings.append(f"lines {numbers[0]}-{numbers[-1]}: never on the page, across line breaks ({joined})")
    findings.extend(install_order_findings(page.events, version, sha_install, mcp))

    for span in page.spans:
        where = f"line {span.line}"
        reason = never_reason(span.text)
        if reason:
            findings.append(f"{where}: never on the page ({reason}): `{span.text}`")
            continue
        if span.run:
            if span.text in named:
                findings.append(f"{where}: named for the person to run, never run by the agent: `{span.text}`")
            elif span.text not in run_allowed.get(span.step or 0, set()):
                findings.append(f"{where}: `Run:` span not allowed in step {span.step}: `{span.text}`")
            continue
        if span.text.lstrip().startswith(("{", "[")):
            findings.extend(f"{where}: {problem}" for problem in agent_config_problems(span.text, mcp))
            continue
        if span.step == 5 and span.text not in step5_spans:
            findings.append(f"{where}: a span step 5 does not have on the approved page: `{span.text}`")
            continue
        if span.text in text_commands.get(span.step or 0, set()) or span.text in text_spans | one_word_spans:
            continue
        if span.text in any_allowed:
            findings.append(f"{where}: an allowed command named outside the step that has it: `{span.text}`")
        elif is_command(span.text):
            findings.append(f"{where}: command not on the allowed list: `{span.text}`")
        else:
            findings.append(f"{where}: neither an allowed command nor one of the page's text spans: `{span.text}`")
    return findings


def agent_config_problems(block: str, mcp: str) -> list[str]:
    """A JSON span is step 5's block (Cursor's `mcp.json`) character for character: one server, `krishiv`, with the
    `mcp` address only. Text, not a parse, is compared: a parse keeps the last of two equal keys and hides the first.
    """
    expected = json.dumps({"mcpServers": {"krishiv": {"url": mcp}}}, separators=(",", ":"))
    if block == expected:
        return []
    try:
        json.loads(block)
    except json.JSONDecodeError:
        return [f"a JSON span that is not step 5's block (it does not parse): `{block}`"]
    return [f"a JSON span that is not step 5's block {expected}: `{block}`"]


def page_hash(data: bytes) -> str:
    """E9: the SHA-256 of the page's bytes, as the served page is compared with the file the test ran."""
    return hashlib.sha256(data).hexdigest()


def main(argv: list[str] | None = None) -> int:
    """The command line (see the module text)."""
    parser = argparse.ArgumentParser(description="Allowed-list check and hash of the agent onboarding page.")
    commands = parser.add_subparsers(dest="command", required=True)
    check_cmd = commands.add_parser("check", help="check the page against the allowed list")
    check_cmd.add_argument("page", type=Path)
    check_cmd.add_argument("--version", help="the released version the page names (with --sha-install)")
    check_cmd.add_argument("--sha-install", help="the SHA-256 of the release's install.sh the page names")
    check_cmd.add_argument("--mcp", default=DEFAULT_MCP, help="the `mcp` address of step 2")
    hash_cmd = commands.add_parser("hash", help="print the page's SHA-256")
    hash_cmd.add_argument("page", type=Path)
    verify_cmd = commands.add_parser("verify-hash", help="fail unless the page's SHA-256 is the one given")
    verify_cmd.add_argument("page", type=Path)
    verify_cmd.add_argument("sha256")
    args = parser.parse_args(argv)

    if args.command == "check":
        if (args.version is None) != (args.sha_install is None):
            parser.error("--version and --sha-install go together")
        if args.sha_install is not None and not re.fullmatch(r"[0-9a-f]{64}", args.sha_install):
            parser.error("--sha-install is 64 lower-case hex digits")
        if args.version is not None and not RELEASE_VERSION.fullmatch(args.version):
            parser.error("--version is a release version, such as 0.1.0 or 0.2.0-rc.1")
        findings = check(
            args.page.read_text(encoding="utf-8"),
            version=args.version or "<v>",
            sha_install=args.sha_install or "<sha-install>",
            mcp=args.mcp,
        )
        for finding in findings:
            print(f"{args.page}: {finding}", file=sys.stderr)
        if findings:
            return 1
        print(f"{args.page}: the page's commands are the allowed list")
        return 0
    digest = page_hash(args.page.read_bytes())
    if args.command == "hash":
        print(digest)
        return 0
    if digest != args.sha256.lower():
        print(f"{args.page}: SHA-256 {digest}, expected {args.sha256.lower()}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
