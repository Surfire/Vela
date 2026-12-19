#!/usr/bin/env python3
"""Static CI gate for Vela website (site/), Windows UI JS (windows/ui/app.js), and README alignment.

Checks:
1. JS syntax check (`node --check site/app.js` and `node --check windows/ui/app.js`) and Windows
   WebView2 UI IPC contract tests (`node scripts/test-windows-ui-ipc.mjs`).
2. Complete `data-i18n` key parity between `site/index.html` and both `zh` and `en` in `site/app.js`,
   plus verifying no plain HTTP(S) URL is placed inside a `<code>` shell command box.
3. Version & truth-in-advertising guards across `site/` and `README*.md`:
   - No stale `0.6.0` artifact filenames or download links.
   - No forbidden `1120 B` QUIC MTU hard-cap claims.
   - No disabled `250ms 4:4:4` active still-sharpening claims.
   - Required Homebrew Cask command and Windows Desktop Viewer parity present.
4. Local asset existence check for `<img src>`, `<link href>`, `<script src>`, `<video src/poster>`,
   accounting for `.github/workflows/pages.yml` staging `docs/brand/` to `assets/brand/`.
"""

from __future__ import annotations

import argparse
from html.parser import HTMLParser
from pathlib import Path
import re
import shutil
import subprocess
import sys


JS_SYNTAX_TARGETS = (
    "site/app.js",
    "windows/ui/app.js",
)

WINDOWS_UI_IPC_TEST = "scripts/test-windows-ui-ipc.mjs"

TRUTH_SCAN_FILES = (
    "site/index.html",
    "site/app.js",
    "site/styles.css",
    "README.md",
    "README.en.md",
)

FORBIDDEN_PATTERNS: tuple[tuple[str, re.Pattern[str]], ...] = (
    (
        "stale 0.6.0 artifact filename",
        re.compile(r"Vela-0\.6\.0-[A-Za-z0-9._-]+"),
    ),
    (
        "stale v0.6.0 direct download URL",
        re.compile(r"releases/download/v0\.6\.0/"),
    ),
    (
        "stale v0.6.1-rc reference",
        re.compile(r"v0\.6\.1-rc\.\d+|Vela-0\.6\.1-[A-Za-z0-9._-]+"),
    ),
    (
        "wrong USB ADB reverse port (must be tcp:47891 tcp:47891, not tcp:47890)",
        re.compile(r"adb\s+reverse\s+tcp:47891\s+tcp:47890"),
    ),
    (
        "forbidden 1120 B QUIC MTU claim",
        re.compile(r"(?:\b1120\s*B\b|\bMTU\s*1120\b|queue_hevc_stream\([^)\n]*\b1120\b)", re.IGNORECASE),
    ),
    (
        "disabled 250ms 4:4:4 active still-sharpening claim",
        re.compile(
            r"(?:静止\s*250\s*ms|停手\s*250\s*ms|静止\s*4:4:4\s*锐化|250\s*ms\s*4:4:4|"
            r"250\s*ms\s+lossless\s+4:4:4|idle\s*>\s*250\s*ms[^\n]*4:4:4|idle_ms\s*>=\s*250)",
            re.IGNORECASE,
        ),
    ),
)

BREW_CASK_CMD = "brew install --cask --no-quarantine surfire/tap/vela"


class SiteHtmlInspector(HTMLParser):
    """Collect data-i18n keys, local asset references, and <code> text contents from site/index.html."""

    def __init__(self) -> None:
        super().__init__(convert_charrefs=True)
        self.i18n_keys: list[str] = []
        self.assets: list[tuple[str, str, int]] = []  # (tag.attr, ref, lineno)
        self.code_blocks: list[tuple[int, str]] = []
        self._in_code = False
        self._code_buf: list[str] = []
        self._code_line = 0

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        attr_map = {k.lower(): (v or "") for k, v in attrs}
        lineno = self.getpos()[0]

        if "data-i18n" in attr_map:
            key = attr_map["data-i18n"].strip()
            if key:
                self.i18n_keys.append(key)

        if tag == "img" and attr_map.get("src"):
            self.assets.append(("img[src]", attr_map["src"].strip(), lineno))
        elif tag == "link" and attr_map.get("href"):
            self.assets.append(("link[href]", attr_map["href"].strip(), lineno))
        elif tag == "script" and attr_map.get("src"):
            self.assets.append(("script[src]", attr_map["src"].strip(), lineno))
        elif tag == "video":
            if attr_map.get("src"):
                self.assets.append(("video[src]", attr_map["src"].strip(), lineno))
            if attr_map.get("poster"):
                self.assets.append(("video[poster]", attr_map["poster"].strip(), lineno))
        elif tag == "source" and attr_map.get("src"):
            self.assets.append(("source[src]", attr_map["src"].strip(), lineno))

        if tag == "code":
            self._in_code = True
            self._code_buf = []
            self._code_line = lineno

    def handle_endtag(self, tag: str) -> None:
        if tag == "code" and self._in_code:
            self.code_blocks.append((self._code_line, "".join(self._code_buf).strip()))
            self._in_code = False
            self._code_buf = []

    def handle_data(self, data: str) -> None:
        if self._in_code:
            self._code_buf.append(data)


def _find_matching_brace(text: str, open_idx: int) -> int:
    """Return index of '}' matching '{' at open_idx, respecting JS strings and comments."""
    depth = 0
    i = open_idx
    n = len(text)
    in_str: str | None = None
    in_line_comment = False
    in_block_comment = False

    while i < n:
        ch = text[i]
        nxt = text[i + 1] if i + 1 < n else ""

        if in_line_comment:
            if ch == "\n":
                in_line_comment = False
            i += 1
            continue

        if in_block_comment:
            if ch == "*" and nxt == "/":
                in_block_comment = False
                i += 2
                continue
            i += 1
            continue

        if in_str is not None:
            if ch == "\\":
                i += 2
                continue
            if ch == in_str:
                in_str = None
            i += 1
            continue

        if ch == "/" and nxt == "/":
            in_line_comment = True
            i += 2
            continue
        if ch == "/" and nxt == "*":
            in_block_comment = True
            i += 2
            continue
        if ch in ('"', "'", "`"):
            in_str = ch
            i += 1
            continue
        if ch == "{":
            depth += 1
        elif ch == "}":
            depth -= 1
            if depth == 0:
                return i
        i += 1

    raise ValueError(f"Unclosed '{{' starting at offset {open_idx}")


def _extract_js_string_entries(obj_body: str) -> dict[str, str]:
    """Parse top-level `key: "value"` string entries inside a flat JS object literal."""
    entries: dict[str, str] = {}
    i = 0
    n = len(obj_body)

    while i < n:
        # Skip whitespace, commas, and comments
        ch = obj_body[i]
        if ch in " \t\r\n,":
            i += 1
            continue
        if ch == "/" and i + 1 < n and obj_body[i + 1] == "/":
            nl = obj_body.find("\n", i + 2)
            i = n if nl == -1 else nl + 1
            continue
        if ch == "/" and i + 1 < n and obj_body[i + 1] == "*":
            end = obj_body.find("*/", i + 2)
            i = n if end == -1 else end + 2
            continue

        # Parse identifier or quoted key
        m_key = re.match(r"""(?:([A-Za-z_$][A-Za-z0-9_$]*)|"([^"]+)"|'([^']+)')\s*:\s*""", obj_body[i:])
        if not m_key:
            raise ValueError(f"Unexpected token in COPY dictionary near: {obj_body[i:i + 40]!r}")
        key = m_key.group(1) or m_key.group(2) or m_key.group(3)
        i += m_key.end()

        if i >= n or obj_body[i] not in ('"', "'"):
            raise ValueError(f"Expected string literal value for COPY key '{key}'")

        quote = obj_body[i]
        i += 1
        buf: list[str] = []
        while i < n:
            c = obj_body[i]
            if c == "\\" and i + 1 < n:
                esc = obj_body[i + 1]
                buf.append({
                    "n": "\n",
                    "r": "\r",
                    "t": "\t",
                    "\\": "\\",
                    '"': '"',
                    "'": "'",
                }.get(esc, esc))
                i += 2
                continue
            if c == quote:
                i += 1
                break
            buf.append(c)
            i += 1
        entries[key] = "".join(buf)

    return entries


def extract_copy_dictionaries(app_js_text: str) -> dict[str, dict[str, str]]:
    """Extract `zh` and `en` dictionaries from `var COPY = { ... }` in site/app.js."""
    m_copy = re.search(r"\b(?:var|const|let)\s+COPY\s*=\s*\{", app_js_text)
    if not m_copy:
        raise ValueError("Could not find `COPY = { ... }` dictionary in site/app.js")
    copy_open = m_copy.end() - 1
    copy_close = _find_matching_brace(app_js_text, copy_open)
    copy_body = app_js_text[copy_open + 1 : copy_close]

    result: dict[str, dict[str, str]] = {}
    for lang in ("zh", "en"):
        m_lang = re.search(rf"\b{lang}\s*:\s*\{{", copy_body)
        if not m_lang:
            raise ValueError(f"Missing `{lang}: {{ ... }}` dictionary inside COPY in site/app.js")
        lang_open = m_lang.end() - 1
        lang_close = _find_matching_brace(copy_body, lang_open)
        result[lang] = _extract_js_string_entries(copy_body[lang_open + 1 : lang_close])
    return result


def check_node_syntax(root: Path, require_node: bool, failures: list[str]) -> tuple[int, bool]:
    node_bin = shutil.which("node")
    if not node_bin:
        if require_node:
            failures.append("node: --require-node was set, but `node` is not installed on PATH")
        else:
            print("[vela] NOTE: `node` not found on PATH; skipped `node --check`.", file=sys.stderr)
        return 0, False

    checked = 0
    for rel_path in JS_SYNTAX_TARGETS:
        target = root / rel_path
        if not target.is_file():
            failures.append(f"node --check: missing file {rel_path}")
            continue
        proc = subprocess.run(
            [node_bin, "--check", str(target)],
            capture_output=True,
            text=True,
            check=False,
        )
        checked += 1
        if proc.returncode != 0:
            detail = (proc.stderr or proc.stdout).strip().splitlines()
            first = detail[0] if detail else f"exit code {proc.returncode}"
            failures.append(f"node --check failed for {rel_path}: {first}")
    return checked, True


def check_windows_ui_ipc(root: Path, node_used: bool, failures: list[str]) -> bool:
    if not node_used:
        return False

    node_bin = shutil.which("node")
    if not node_bin:
        return False

    script = root / WINDOWS_UI_IPC_TEST
    if not script.is_file():
        failures.append(f"node UI IPC test: missing file {WINDOWS_UI_IPC_TEST}")
        return False

    proc = subprocess.run(
        [node_bin, str(script)],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        detail = (proc.stderr or proc.stdout).strip().splitlines()
        first = detail[0] if detail else f"exit code {proc.returncode}"
        failures.append(f"{WINDOWS_UI_IPC_TEST} failed: {first}")
        return False
    return True


def is_external_ref(ref: str) -> bool:
    lower = ref.lower()
    return (
        lower.startswith("http://")
        or lower.startswith("https://")
        or lower.startswith("//")
        or lower.startswith("data:")
        or lower.startswith("mailto:")
        or lower.startswith("#")
    )


def resolve_site_asset(root: Path, ref: str) -> bool:
    clean = ref.split("#", 1)[0].split("?", 1)[0].strip()
    if not clean:
        return True
    rel = clean.lstrip("/") if clean.startswith("/") else clean
    norm = Path(rel)
    # Check direct site/<ref>
    if (root / "site" / norm).is_file():
        return True
    # Account for .github/workflows/pages.yml staging docs/brand/ -> _site/assets/brand/,
    # docs/assets/ -> _site/docs/assets/, and SKILL.md -> _site/SKILL.md
    parts = norm.parts
    if len(parts) >= 3 and parts[0] == "assets" and parts[1] == "brand":
        brand_rel = Path(*parts[2:])
        if (root / "docs" / "brand" / brand_rel).is_file():
            return True
    if len(parts) >= 3 and parts[0] == "docs" and parts[1] == "assets":
        asset_rel = Path(*parts[2:])
        if (root / "docs" / "assets" / asset_rel).is_file():
            return True
    if parts == ("SKILL.md",) and (root / "SKILL.md").is_file():
        return True
    return False


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="Validate Vela website, i18n parity, UI JS syntax, and claims.")
    parser.add_argument(
        "--require-node",
        action="store_true",
        help="Fail if `node` is unavailable on PATH instead of skipping `node --check`.",
    )
    args = parser.parse_args(argv)

    root = Path(__file__).resolve().parent.parent
    failures: list[str] = []

    # 1. JS syntax verification & Windows UI IPC contract tests
    js_checked, node_used = check_node_syntax(root, args.require_node, failures)
    ui_ipc_ok = check_windows_ui_ipc(root, node_used, failures)

    # 2. Parse site/index.html & site/app.js for i18n parity, code-box hygiene, and local assets
    index_path = root / "site/index.html"
    app_js_path = root / "site/app.js"
    if not index_path.is_file():
        failures.append("Missing site/index.html")
    if not app_js_path.is_file():
        failures.append("Missing site/app.js")

    html_keys_unique: set[str] = set()
    local_assets_checked = 0
    copy_dicts: dict[str, dict[str, str]] = {}

    if index_path.is_file() and app_js_path.is_file():
        html_text = index_path.read_text(encoding="utf-8")
        app_js_text = app_js_path.read_text(encoding="utf-8")

        inspector = SiteHtmlInspector()
        inspector.feed(html_text)
        html_keys_unique = set(inspector.i18n_keys)

        # Verify no plain HTTP(S) URL sits inside a <code> shell command box
        for lineno, content in inspector.code_blocks:
            if re.search(r"https?://", content, re.IGNORECASE):
                failures.append(
                    f"site/index.html:{lineno}: plain URL found inside <code> element ({content!r}); "
                    "render download URLs as links/CTAs instead of shell command boxes"
                )

        # Extract COPY.zh and COPY.en dictionaries
        try:
            copy_dicts = extract_copy_dictionaries(app_js_text)
        except ValueError as exc:
            failures.append(f"site/app.js: {exc}")

        if copy_dicts:
            zh_keys = set(copy_dicts["zh"].keys())
            en_keys = set(copy_dicts["en"].keys())

            missing_in_zh = sorted(html_keys_unique - zh_keys)
            missing_in_en = sorted(html_keys_unique - en_keys)
            if missing_in_zh:
                failures.append(f"site/app.js COPY.zh missing data-i18n keys: {', '.join(missing_in_zh)}")
            if missing_in_en:
                failures.append(f"site/app.js COPY.en missing data-i18n keys: {', '.join(missing_in_en)}")

            zh_only = sorted(zh_keys - en_keys)
            en_only = sorted(en_keys - zh_keys)
            if zh_only:
                failures.append(f"site/app.js COPY.en missing keys present in COPY.zh: {', '.join(zh_only)}")
            if en_only:
                failures.append(f"site/app.js COPY.zh missing keys present in COPY.en: {', '.join(en_only)}")

            for lang in ("zh", "en"):
                for key, val in copy_dicts[lang].items():
                    if not val.strip():
                        failures.append(f"site/app.js COPY.{lang}.{key} is empty")
                # Guard Windows Desktop Viewer parity in platWinBody
                win_body = copy_dicts[lang].get("platWinBody", "")
                if "viewer" not in win_body.lower() and "桌面互控" not in win_body:
                    failures.append(
                        f"site/app.js COPY.{lang}.platWinBody must mention Windows Desktop-to-Desktop Viewer parity"
                    )
                # Guard Homebrew Cask command in cmdMac
                if copy_dicts[lang].get("cmdMac", "").strip() != BREW_CASK_CMD:
                    failures.append(
                        f"site/app.js COPY.{lang}.cmdMac expected '{BREW_CASK_CMD}', got {copy_dicts[lang].get('cmdMac')!r}"
                    )
                # Ensure no cmd* entry holds a plain URL
                for key, val in copy_dicts[lang].items():
                    if key.startswith("cmd") and re.search(r"https?://", val, re.IGNORECASE):
                        failures.append(
                            f"site/app.js COPY.{lang}.{key} must not contain a plain URL ({val!r})"
                        )

        # 4. Local asset existence check
        for tag_attr, ref, lineno in inspector.assets:
            if is_external_ref(ref):
                continue
            local_assets_checked += 1
            if not resolve_site_asset(root, ref):
                failures.append(f"site/index.html:{lineno}: missing local asset {tag_attr}='{ref}'")

    # 3. Version & truth-in-advertising guards across site/ and README*.md
    for rel_path in TRUTH_SCAN_FILES:
        file_path = root / rel_path
        if not file_path.is_file():
            failures.append(f"Missing required documentation/site file: {rel_path}")
            continue
        text = file_path.read_text(encoding="utf-8")
        for lineno, line in enumerate(text.splitlines(), start=1):
            for label, pattern in FORBIDDEN_PATTERNS:
                if pattern.search(line):
                    failures.append(f"{rel_path}:{lineno}: {label}")

    for readme_rel in ("README.md", "README.en.md"):
        readme_path = root / readme_rel
        if readme_path.is_file():
            rtext = readme_path.read_text(encoding="utf-8")
            if BREW_CASK_CMD not in rtext:
                failures.append(f"{readme_rel}: missing Homebrew Cask command '{BREW_CASK_CMD}'")

    if failures:
        print("ERROR: Site & UI static verification failed:", file=sys.stderr)
        for item in failures:
            print(f"  - {item}", file=sys.stderr)
        return 1

    if node_used:
        ipc_suffix = " + Windows UI IPC contract" if ui_ipc_ok else ""
        node_status = f"{js_checked} JS syntax checks{ipc_suffix} via node"
    else:
        node_status = "node skipped"
    print(
        f"[vela] Site & UI gate passed ({node_status}, {len(html_keys_unique)} HTML data-i18n keys "
        f"matched across zh/en, {local_assets_checked} local assets verified, "
        f"{len(TRUTH_SCAN_FILES)} files scanned for version & truth-in-advertising)."
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
