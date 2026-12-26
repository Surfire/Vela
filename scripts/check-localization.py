#!/usr/bin/env python3
"""Validate platform-native localization parity across macOS, Android, and Windows.

Checks:
1. macOS:
   - macos/Package.swift declares defaultLocalization: "en"
   - Localizable.xcstrings and InfoPlist.xcstrings are valid String Catalog JSON
   - Every key has non-empty en and zh-Hans stringUnit values
   - English values contain no CJK characters
   - Every L10n.tr("...") call in macos/Sources/VelaHostApp/*.swift exists in Localizable.xcstrings
2. Android:
   - res/values/strings.xml and res/values-zh-rCN/strings.xml are valid XML with identical key sets
   - Format specifiers (%1$s, %1$d, etc.) match between en and zh-rCN for every key
   - English values contain no CJK characters (except settings_language_zh = "简体中文")
   - res/xml/locales_config.xml declares en and zh-Hans
   - AndroidManifest.xml registers android:localeConfig="@xml/locales_config"
3. Windows:
   - windows/ui/index.html pairs every data-zh with data-en
   - Every data-zh-placeholder is paired with data-en-placeholder
   - No placeholder containing CJK is missing data-en-placeholder
   - No <option> containing CJK (outside #opt-lang) is missing data-en
"""

from __future__ import annotations

import argparse
from html.parser import HTMLParser
import json
from pathlib import Path
import re
import sys
import tempfile
import xml.etree.ElementTree as ET

REPO_ROOT = Path(__file__).resolve().parent.parent
CJK_RE = re.compile(r"[\u4e00-\u9fff]")
ANDROID_FMT_RE = re.compile(r"%(?:\d+\$)?[-#+ 0,(]*\d*(?:\.\d+)?[a-zA-Z%]")
SWIFT_TR_RE = re.compile(r'\bL10n\.tr\(\s*"([^"]+)"')
MACOS_FMT_RE = re.compile(r"%(?:\d+\$)?[@dDuUxXoOfeEgGcCsSpaAF]|%lld|%llu")

ALLOWED_EN_CJK_KEYS = {"settings_language_zh"}
ALLOWED_EMPTY_EN_KEYS = {"common.colophon.suffix"}


def check_macos(root: Path) -> list[str]:
    errors: list[str] = []
    pkg_swift = root / "macos" / "Package.swift"
    if not pkg_swift.is_file():
        errors.append(f"Missing {pkg_swift}")
    else:
        pkg_text = pkg_swift.read_text(encoding="utf-8")
        if 'defaultLocalization: "en"' not in pkg_text:
            errors.append('macos/Package.swift must declare defaultLocalization: "en"')

    res_dir = root / "macos" / "Sources" / "VelaHostApp" / "Resources"
    localizable_keys: set[str] = set()
    for catalog_name in ("Localizable.xcstrings", "InfoPlist.xcstrings"):
        catalog_path = res_dir / catalog_name
        if not catalog_path.is_file():
            errors.append(f"Missing macOS String Catalog: {catalog_path}")
            continue
        try:
            data = json.loads(catalog_path.read_text(encoding="utf-8"))
        except json.JSONDecodeError as exc:
            errors.append(f"Invalid JSON in {catalog_name}: {exc}")
            continue

        if data.get("sourceLanguage") != "en":
            errors.append(f"{catalog_name}: sourceLanguage must be 'en', got {data.get('sourceLanguage')!r}")

        strings = data.get("strings")
        if not isinstance(strings, dict) or not strings:
            errors.append(f"{catalog_name}: 'strings' must be a non-empty object")
            continue

        if catalog_name == "Localizable.xcstrings":
            localizable_keys = set(strings.keys())

        for key, entry in strings.items():
            locs = entry.get("localizations") if isinstance(entry, dict) else None
            if not isinstance(locs, dict):
                errors.append(f"{catalog_name}[{key}]: missing 'localizations'")
                continue
            values: dict[str, str] = {}
            for lang in ("en", "zh-Hans"):
                val = locs.get(lang, {}).get("stringUnit", {}).get("value")
                allow_empty = lang == "en" and key in ALLOWED_EMPTY_EN_KEYS
                if not isinstance(val, str) or (not allow_empty and not val.strip()):
                    errors.append(f"{catalog_name}[{key}]: missing or empty {lang} stringUnit.value")
                else:
                    values[lang] = val
            if "en" in values and key not in ALLOWED_EN_CJK_KEYS and CJK_RE.search(values["en"]):
                errors.append(f"{catalog_name}[{key}]: English value contains CJK characters: {values['en']!r}")
            if "en" in values and "zh-Hans" in values:
                en_fmt = sorted(MACOS_FMT_RE.findall(values["en"]))
                zh_fmt = sorted(MACOS_FMT_RE.findall(values["zh-Hans"]))
                if en_fmt != zh_fmt:
                    errors.append(
                        f"{catalog_name}[{key}]: format specifier mismatch en={en_fmt} vs zh-Hans={zh_fmt}"
                    )

    swift_dir = root / "macos" / "Sources" / "VelaHostApp"
    if swift_dir.is_dir() and localizable_keys:
        for swift_file in sorted(swift_dir.glob("*.swift")):
            text = swift_file.read_text(encoding="utf-8")
            for match in SWIFT_TR_RE.finditer(text):
                key = match.group(1)
                if key not in localizable_keys:
                    errors.append(
                        f"macos/{swift_file.name}: L10n.tr({key!r}) not found in Localizable.xcstrings"
                    )

    return errors


def _parse_android_strings(xml_path: Path) -> tuple[dict[str, str], list[str]]:
    errors: list[str] = []
    result: dict[str, str] = {}
    if not xml_path.is_file():
        return result, [f"Missing Android strings file: {xml_path}"]
    try:
        tree = ET.parse(xml_path)
    except ET.ParseError as exc:
        return result, [f"Invalid XML in {xml_path}: {exc}"]
    root_el = tree.getroot()
    if root_el.tag != "resources":
        errors.append(f"{xml_path}: root tag must be <resources>, got <{root_el.tag}>")
        return result, errors
    for child in root_el:
        if child.tag != "string":
            continue
        name = child.attrib.get("name", "").strip()
        if not name:
            errors.append(f"{xml_path}: <string> missing name attribute")
            continue
        if name in result:
            errors.append(f"{xml_path}: duplicate string key {name!r}")
            continue
        text = "".join(child.itertext())
        if not text.strip():
            errors.append(f"{xml_path}: empty value for key {name!r}")
        result[name] = text
    return result, errors


def check_android(root: Path) -> list[str]:
    errors: list[str] = []
    res_dir = root / "android" / "app" / "src" / "main" / "res"
    en_xml = res_dir / "values" / "strings.xml"
    zh_xml = res_dir / "values-zh-rCN" / "strings.xml"

    en_map, en_errs = _parse_android_strings(en_xml)
    zh_map, zh_errs = _parse_android_strings(zh_xml)
    errors.extend(en_errs)
    errors.extend(zh_errs)

    if not en_errs and not zh_errs:
        en_keys = set(en_map.keys())
        zh_keys = set(zh_map.keys())
        for missing in sorted(en_keys - zh_keys):
            errors.append(f"Android values-zh-rCN/strings.xml missing key: {missing}")
        for extra in sorted(zh_keys - en_keys):
            errors.append(f"Android values/strings.xml missing key: {extra}")

        for key in sorted(en_keys & zh_keys):
            en_val = en_map[key]
            zh_val = zh_map[key]
            if key not in ALLOWED_EN_CJK_KEYS and CJK_RE.search(en_val):
                errors.append(f"Android values/strings.xml[{key}]: English value contains CJK: {en_val!r}")
            en_fmt = sorted(ANDROID_FMT_RE.findall(en_val))
            zh_fmt = sorted(ANDROID_FMT_RE.findall(zh_val))
            if en_fmt != zh_fmt:
                errors.append(
                    f"Android strings.xml[{key}]: format specifier mismatch en={en_fmt} vs zh-rCN={zh_fmt}"
                )

    locales_xml = res_dir / "xml" / "locales_config.xml"
    if not locales_xml.is_file():
        errors.append(f"Missing Android locales_config.xml: {locales_xml}")
    else:
        locales_text = locales_xml.read_text(encoding="utf-8")
        for tag in ('android:name="en"', 'android:name="zh-Hans"'):
            if tag not in locales_text:
                errors.append(f"Android locales_config.xml missing {tag}")

    manifest_xml = root / "android" / "app" / "src" / "main" / "AndroidManifest.xml"
    if not manifest_xml.is_file():
        errors.append(f"Missing AndroidManifest.xml: {manifest_xml}")
    else:
        manifest_text = manifest_xml.read_text(encoding="utf-8")
        if 'android:localeConfig="@xml/locales_config"' not in manifest_text:
            errors.append('AndroidManifest.xml must declare android:localeConfig="@xml/locales_config"')

    return errors


class _WindowsHtmlAudit(HTMLParser):
    def __init__(self) -> None:
        super().__init__()
        self.errors: list[str] = []
        self._select_id: str | None = None
        self._in_option: bool = False
        self._option_attrs: dict[str, str] = {}
        self._option_text: list[str] = []

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        attr_map = {k: (v or "") for k, v in attrs}
        if tag == "select":
            self._select_id = attr_map.get("id")
        if tag == "option":
            self._in_option = True
            self._option_attrs = attr_map
            self._option_text = []

        if "data-zh" in attr_map:
            if "data-en" not in attr_map:
                self.errors.append(f"<{tag}> with data-zh={attr_map['data-zh']!r} is missing data-en")
            elif CJK_RE.search(attr_map["data-en"]):
                self.errors.append(f"<{tag}> data-en contains CJK: {attr_map['data-en']!r}")

        if "data-zh-placeholder" in attr_map:
            if not attr_map.get("data-en-placeholder", "").strip():
                self.errors.append(
                    f"<{tag}> with data-zh-placeholder={attr_map['data-zh-placeholder']!r} is missing data-en-placeholder"
                )
            elif CJK_RE.search(attr_map["data-en-placeholder"]):
                self.errors.append(
                    f"<{tag}> data-en-placeholder contains CJK: {attr_map['data-en-placeholder']!r}"
                )

        placeholder = attr_map.get("placeholder", "")
        if placeholder and CJK_RE.search(placeholder):
            if not attr_map.get("data-en-placeholder", "").strip():
                self.errors.append(
                    f"<{tag} id={attr_map.get('id', '')!r}> has CJK placeholder {placeholder!r} without data-en-placeholder"
                )

    def handle_data(self, data: str) -> None:
        if self._in_option:
            self._option_text.append(data)

    def handle_endtag(self, tag: str) -> None:
        if tag == "option" and self._in_option:
            text = "".join(self._option_text).strip()
            if self._select_id != "opt-lang" and CJK_RE.search(text):
                if not self._option_attrs.get("data-en", "").strip():
                    self.errors.append(
                        f"<option> inside select#{self._select_id or '?'} has CJK text {text!r} without data-en"
                    )
            self._in_option = False
            self._option_attrs = {}
            self._option_text = []
        if tag == "select":
            self._select_id = None


def check_windows(root: Path) -> list[str]:
    html_path = root / "windows" / "ui" / "index.html"
    if not html_path.is_file():
        return [f"Missing Windows UI HTML: {html_path}"]
    parser = _WindowsHtmlAudit()
    parser.feed(html_path.read_text(encoding="utf-8"))
    return parser.errors


def run_all_checks(root: Path) -> list[str]:
    errors: list[str] = []
    errors.extend(check_macos(root))
    errors.extend(check_android(root))
    errors.extend(check_windows(root))
    return errors


def run_self_test() -> int:
    with tempfile.TemporaryDirectory(prefix="vela-l10n-selftest-") as tmp:
        root = Path(tmp)
        # Valid fixture
        (root / "macos" / "Sources" / "VelaHostApp" / "Resources").mkdir(parents=True)
        (root / "macos" / "Package.swift").write_text(
            'let package = Package(name: "VelaHost", defaultLocalization: "en")\n',
            encoding="utf-8",
        )
        catalog = {
            "sourceLanguage": "en",
            "strings": {
                "hello": {
                    "localizations": {
                        "en": {"stringUnit": {"state": "translated", "value": "Hello %@"}},
                        "zh-Hans": {"stringUnit": {"state": "translated", "value": "你好 %@"}},
                    }
                }
            },
            "version": "1.0",
        }
        for name in ("Localizable.xcstrings", "InfoPlist.xcstrings"):
            (root / "macos" / "Sources" / "VelaHostApp" / "Resources" / name).write_text(
                json.dumps(catalog), encoding="utf-8"
            )
        (root / "macos" / "Sources" / "VelaHostApp" / "Sample.swift").write_text(
            'let x = L10n.tr("hello")\n', encoding="utf-8"
        )

        (root / "android" / "app" / "src" / "main" / "res" / "values").mkdir(parents=True)
        (root / "android" / "app" / "src" / "main" / "res" / "values-zh-rCN").mkdir(parents=True)
        (root / "android" / "app" / "src" / "main" / "res" / "xml").mkdir(parents=True)
        (root / "android" / "app" / "src" / "main" / "res" / "values" / "strings.xml").write_text(
            '<?xml version="1.0" encoding="utf-8"?><resources><string name="k">Hi %1$s</string></resources>',
            encoding="utf-8",
        )
        (root / "android" / "app" / "src" / "main" / "res" / "values-zh-rCN" / "strings.xml").write_text(
            '<?xml version="1.0" encoding="utf-8"?><resources><string name="k">你好 %1$s</string></resources>',
            encoding="utf-8",
        )
        (root / "android" / "app" / "src" / "main" / "res" / "xml" / "locales_config.xml").write_text(
            '<locale-config xmlns:android="http://schemas.android.com/apk/res/android">'
            '<locale android:name="en"/><locale android:name="zh-Hans"/></locale-config>',
            encoding="utf-8",
        )
        (root / "android" / "app" / "src" / "main" / "AndroidManifest.xml").write_text(
            '<manifest><application android:localeConfig="@xml/locales_config"/></manifest>',
            encoding="utf-8",
        )

        (root / "windows" / "ui").mkdir(parents=True)
        (root / "windows" / "ui" / "index.html").write_text(
            '<input id="a" placeholder="中文" data-zh-placeholder="中文" data-en-placeholder="English" />'
            '<select id="m"><option data-zh="自动" data-en="Auto">自动</option></select>',
            encoding="utf-8",
        )

        errs = run_all_checks(root)
        assert not errs, f"Expected valid fixture to pass, got: {errs}"

        # Break Windows placeholder & Android key parity
        (root / "windows" / "ui" / "index.html").write_text(
            '<input id="a" placeholder="中文" />', encoding="utf-8"
        )
        (root / "android" / "app" / "src" / "main" / "res" / "values-zh-rCN" / "strings.xml").write_text(
            '<?xml version="1.0" encoding="utf-8"?><resources></resources>', encoding="utf-8"
        )
        bad_errs = run_all_checks(root)
        assert len(bad_errs) >= 2, f"Expected errors on broken fixture, got: {bad_errs}"

    print("check-localization.py self-test: OK")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="Validate Vela localization parity across platforms.")
    parser.add_argument("--self-test", action="store_true", help="Run built-in unit self-test")
    parser.add_argument("--root", type=Path, default=REPO_ROOT, help="Repository root path")
    args = parser.parse_args()

    if args.self_test:
        return run_self_test()

    errors = run_all_checks(args.root)
    if errors:
        print(f"Localization check FAILED ({len(errors)} issue(s)):", file=sys.stderr)
        for err in errors:
            print(f"  - {err}", file=sys.stderr)
        return 1

    print("check-localization.py: OK (macOS, Android, Windows localization parity verified)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
