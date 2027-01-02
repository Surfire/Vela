#!/usr/bin/env python3
"""Extract per-version notes from CHANGELOG.md and render rich bilingual GitHub Release bodies."""

from __future__ import annotations

import argparse
from pathlib import Path
import re
import sys


_HEADING_RE = re.compile(
    r"^##\s+\[?v?(?P<ver>[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?)\]?(?:\s|$|（|\()",
    re.ASCII,
)


# Older changelog summaries included the source-default build as a heading badge.
# CI can raise the packaged build, so the release body uses its own build metadata.
_SUMMARY_BUILD_BADGE_RE = re.compile(
    r" ?(?:（build [0-9]+）|\(build [0-9]+\))(?=[：:]|\s*\*\*$)"
    r"|[，,] *build [0-9]+(?=[）)]\s*\*\*$)",
    re.IGNORECASE,
)


def normalize_version(tag_or_version: str) -> str:
    return tag_or_version.strip().lstrip("vV")


def extract_changelog_section(changelog_text: str, tag_or_version: str) -> str | None:
    """Return the release notes without the legacy build badge in the lead summary."""
    target = normalize_version(tag_or_version)
    lines = changelog_text.splitlines()
    collecting = False
    collected: list[str] = []

    for line in lines:
        if line.startswith("## "):
            if collecting:
                break
            m = _HEADING_RE.match(line.strip())
            if m and m.group("ver") == target:
                collecting = True
                continue
        elif collecting:
            collected.append(line)

    if not collecting:
        return None

    # Trim leading/trailing blank lines and trailing horizontal rules (`---`)
    while collected and not collected[0].strip():
        collected.pop(0)
    while collected and (not collected[-1].strip() or collected[-1].strip() == "---"):
        collected.pop()
    if collected and collected[0].startswith(">"):
        collected[0] = _SUMMARY_BUILD_BADGE_RE.sub("", collected[0], count=1)
    body = "\n".join(collected).strip()
    return body or None


def extract_short_summary(changelog_text: str, tag_or_version: str, fallback: str) -> str:
    """Extract a concise single-line summary for vela-update-*.json `notes`."""
    section = extract_changelog_section(changelog_text, tag_or_version)
    if not section:
        return fallback

    for raw_line in section.splitlines():
        line = raw_line.strip()
        if not line:
            continue
        if line.startswith(">"):
            cleaned = line.lstrip(">").strip()
            cleaned = re.sub(r"\*\*([^*]+)\*\*", r"\1", cleaned)
            cleaned = cleaned.replace("`", "")
            if cleaned:
                return cleaned
        if line.startswith("- "):
            cleaned = line[2:].strip()
            cleaned = re.sub(r"\*\*([^*]+)\*\*", r"\1", cleaned)
            cleaned = cleaned.replace("`", "")
            if cleaned:
                return cleaned
    return fallback


def render_github_release_body(
    *,
    tag: str,
    build_number: str,
    repo: str,
    changelog_section: str | None,
    input_notes: str = "",
    is_prerelease: bool = False,
    macos_included: bool = True,
    macos_signed: bool = False,
    android_signed: bool = True,
    armv7_included: bool = True,
    windows_included: bool = True,
) -> str:
    version = normalize_version(tag)
    stage_label = (
        "预发布候选版 / Prerelease"
        if is_prerelease
        else "正式版 / General Availability"
    )
    build_part = f"build {build_number} · " if build_number else ""

    parts: list[str] = [
        f"### Vela {tag}（{build_part}{stage_label}）",
        "",
        (
            f"🌐 **官网与概念短片 / Website & Teaser Film**：<https://surfire.github.io/Vela/>"
            f" · 📋 **完整历史日志 / Full Changelog**："
            f"[CHANGELOG.md](https://github.com/{repo}/blob/{tag}/CHANGELOG.md)"
        ),
    ]

    if macos_included and not macos_signed:
        parts.extend(
            [
                "",
                "> **macOS 升级前 / Before upgrading on macOS**",
                "> 本版 macOS 社区发行件采用 ad-hoc 签名。升级可能需要重新授权，请在能直接操作 Mac 时更新。",
                "> 更新后若 Vela 显示「核心权限待开启」，在「系统设置 → 隐私与安全性」中为新版 VelaHost 开启"
                "「辅助功能」和「录屏与系统录音」。若旧条目已开启但 Vela 仍提示缺少权限，"
                "移除对应的旧条目，再添加 `/Applications/VelaHost.app` 并开启权限。退出并重新打开 Vela。",
                "> This community macOS release is ad-hoc signed. Update when you have local access to your Mac "
                "in case macOS asks for permission again.",
                "> If Vela shows permissions as pending after updating, enable **Accessibility** and "
                "**Screen & System Audio Recording** for the updated VelaHost in **System Settings → Privacy & Security**. "
                "If an enabled entry still does not work, remove the old entry, add `/Applications/VelaHost.app` again, "
                "then grant access and reopen Vela.",
            ]
        )

    if input_notes.strip():
        parts.extend(["", input_notes.strip()])

    if is_prerelease:
        base_tag = tag.split("-", 1)[0]
        parts.extend(
            [
                "",
                (
                    f"> **预发布版本 / Prerelease (`{tag}`)**：用于 `{base_tag}` 正式版发布前验证，"
                    "不会自动同步至 Homebrew 稳定通道。"
                ),
                (
                    f"> This release candidate is intended for pre-GA verification before "
                    f"`{base_tag}` and is not synced to Homebrew stable."
                ),
            ]
        )

    if changelog_section:
        parts.extend(["", "---", "", changelog_section.strip()])

    parts.extend(["", "---", "", "#### 安装与校验 / Install & Verify"])

    # macOS section
    parts.append("")
    parts.append("##### macOS Host（Apple Silicon `arm64`，macOS 15.0+）")
    if macos_included:
        if not is_prerelease:
            parts.extend(
                [
                    "- **Homebrew Cask**（推荐）：",
                    "  ```sh",
                    "  brew install --cask --no-quarantine surfire/tap/vela",
                    "  ```",
                ]
            )
        parts.append(
            "- **安装包 / Artifacts**：`Vela-macos-arm64.dmg`（拖拽安装）、"
            "`Vela-macos-arm64.zip`、`vela-update-macos.json(.sig)`"
        )
        if not macos_signed:
            parts.extend(
                [
                    "",
                    "> **首次启动说明（社区 Ad-hoc 构建） / First-launch note (Community ad-hoc build)**：",
                    "> 将 `VelaHost.app` 拖入 `/Applications` 后，在终端执行一次：",
                    "> ```sh",
                    "> xattr -dr com.apple.quarantine /Applications/VelaHost.app",
                    "> ```",
                    "> 如需使用本机签名后的应用内更新，参见 [macOS 安装与权限说明]"
                    f"(https://github.com/{repo}/blob/{tag}/docs/i18n/README.zh-CN.md)。",
                    "> See the [installation and permissions guide]"
                    f"(https://github.com/{repo}/blob/{tag}/README.md) for optional local signing and in-app updates.",
                ]
            )
    else:
        parts.append(
            "- Skipped in this manual dispatch (`include_macos=false`); "
            "upload local Apple Silicon builds via `scripts/publish-local-macos.sh` if needed."
        )

    # Windows section
    parts.append("")
    parts.append("##### Windows Host（Windows 11 / 10 `x64`，Edge WebView2）")
    if windows_included:
        parts.extend(
            [
                f"- **安装版（推荐）**：`Vela-{version}-win64-setup.exe`（免管理员默认每用户安装；可选安装 `VelaHostService` 系统服务以支持远程锁屏解锁与 UAC 操控）",
                "- **便携版（零残留）**：`Vela-windows-x64-portable.zip`、`vela-update-windows.json(.sig)`",
                "- **自适应虚拟副屏**：搭配 [Virtual Display Driver (MTT VDD)](https://github.com/VirtualDrivers/Virtual-Display-Driver/releases) 或 SudoVDA 即可获得与 macOS 一致的动态虚拟屏与横竖屏秒切。",
            ]
        )
    else:
        parts.append("- Skipped in this manual dispatch (`include_windows=false`).")

    # Android section
    parts.append("")
    if armv7_included:
        parts.append("##### Android Client（Android 9+ / API 28+，`arm64-v8a` / `armeabi-v7a`）")
        parts.append(
            "- **安装包 / Artifacts**：`Vela-android-arm64.apk`（64 位手机 / 平板，推荐）、"
            "`Vela-android-armv7.apk`（32 位设备 / Android 9 电视盒子）、`vela-update-android.json(.sig)`"
        )
    else:
        parts.append("##### Android Client（Android 9+ / API 28+，`arm64-v8a`）")
        parts.append(
            "- **安装包 / Artifacts**：`Vela-android-arm64.apk`（64 位手机 / 平板，推荐）、"
            "`vela-update-android.json(.sig)`"
        )
        parts.append(
            "> **32 位说明 / 32-bit note**：预发布版本默认仅构建 `arm64-v8a` 以加速验证；"
            "`Vela-android-armv7.apk`（32 位设备 / Android 9 电视盒子）随正式版（GA）或手动开启 `include_armv7=true` 提供。"
        )
    if not android_signed:
        parts.append(
            "> **说明 / Note**：此预发布 APK 为未签名构建，如需直接安装请使用本地签名或等待配置正式签名密钥。"
        )

    # Verification section
    parts.extend(
        [
            "",
            "##### 完整性校验 / Checksums & Provenance",
            "- 全量安装包 SHA-256 见 `SHA256SUMS.txt`，所有更新清单均附带独立 Ed25519 签名（`*.json.sig`）：",
            "  ```sh",
            "  shasum -a 256 -c SHA256SUMS.txt",
            "  ```",
            "- 构建溯源证明（SLSA Build Provenance）可通过 [GitHub CLI](https://cli.github.com/) 校验任意已发布安装包、压缩包或 `SHA256SUMS.txt`：",
            "  ```sh",
            f"  gh attestation verify <ARTIFACT_PATH> --repo {repo}",
            "  ```",
        ]
    )

    return "\n".join(parts) + "\n"


def run_self_test() -> None:
    sample = """# Changelog

## [0.7.1] - 2026-12-15

> **修复 Windows 更新器与双端版本号显示（补丁正式版）**

### Fixed
- **Windows**：修复点击立即检查更新误弹设置已保存。

### Highlights (English)
- **Windows**: Fixed Check for Updates firing Save Settings toast.

---

## [0.7.0-rc.6] - 2026-12-14

> **根治国内更新检查旧缓存抢跑**

### Fixed
- **Core**：移除陈旧 CDN 节点。
"""
    sec_71 = extract_changelog_section(sample, "v0.7.1")
    assert sec_71 is not None
    assert "修复点击立即检查更新" in sec_71
    assert "Highlights (English)" in sec_71
    assert "0.7.0-rc.6" not in sec_71
    assert not sec_71.endswith("---")

    sec_rc6 = extract_changelog_section(sample, "0.7.0-rc.6")
    assert sec_rc6 is not None
    assert "移除陈旧 CDN 节点" in sec_rc6

    assert extract_changelog_section(sample, "v9.9.9") is None

    summary = extract_short_summary(sample, "v0.7.1", "fallback")
    assert summary == "修复 Windows 更新器与双端版本号显示（补丁正式版）", summary
    assert extract_short_summary(sample, "v9.9.9", "fallback") == "fallback"

    rendered = render_github_release_body(
        tag="v0.7.1",
        build_number="30",
        repo="Surfire/Vela",
        changelog_section=sec_71,
        is_prerelease=False,
        macos_signed=False,
        android_signed=True,
        windows_included=True,
    )
    assert "### Vela v0.7.1（build 30 · 正式版 / General Availability）" in rendered
    assert "修复点击立即检查更新" in rendered
    assert "brew install --cask --no-quarantine surfire/tap/vela" in rendered
    assert "Vela-0.7.1-win64-setup.exe" in rendered
    assert "Vela-android-arm64.apk" in rendered
    assert "Vela-android-armv7.apk" in rendered
    assert "gh attestation verify <ARTIFACT_PATH> --repo Surfire/Vela" in rendered

    pre = render_github_release_body(
        tag="v0.7.0-rc.6",
        build_number="27",
        repo="Surfire/Vela",
        changelog_section=sec_rc6,
        is_prerelease=True,
        macos_signed=False,
        android_signed=True,
        armv7_included=False,
        windows_included=True,
    )
    assert "预发布候选版 / Prerelease" in pre
    assert "brew install --cask" not in pre
    assert "Vela-android-arm64.apk" in pre
    assert "预发布版本默认仅构建 `arm64-v8a`" in pre

    skip_mac = render_github_release_body(
        tag="v0.9.1-rc.1",
        build_number="71",
        repo="Surfire/Vela",
        changelog_section=sec_rc6,
        is_prerelease=True,
        macos_included=False,
        macos_signed=False,
        android_signed=True,
        armv7_included=False,
        windows_included=True,
    )
    assert "Skipped in this manual dispatch (`include_macos=false`)" in skip_mac
    assert "Vela-macos-arm64.dmg" not in skip_mac
    assert "Before upgrading on macOS" not in skip_mac

    print("[vela] render-release-notes.py self-test passed.")


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(
        description="Extract CHANGELOG.md notes and render structured Vela GitHub Release bodies."
    )
    parser.add_argument("--self-test", action="store_true", help="Run built-in unit tests.")
    sub = parser.add_subparsers(dest="cmd")

    p_sum = sub.add_parser("summary", help="Print a concise single-line summary for update manifests.")
    p_sum.add_argument("--changelog", type=Path, required=True)
    p_sum.add_argument("--tag", required=True)
    p_sum.add_argument("--fallback", default="")
    p_sum.add_argument("--strict", action="store_true")
    p_sum.add_argument("--output", type=Path, default=None)

    p_body = sub.add_parser("body", help="Render the full GitHub Release markdown body.")
    p_body.add_argument("--changelog", type=Path, required=True)
    p_body.add_argument("--tag", required=True)
    p_body.add_argument("--build", default="")
    p_body.add_argument("--repo", default="Surfire/Vela")
    p_body.add_argument("--input-notes", default="")
    p_body.add_argument("--prerelease", action="store_true")
    p_body.add_argument("--skip-macos", action="store_true")
    p_body.add_argument("--macos-signed", action="store_true")
    p_body.add_argument("--android-unsigned", action="store_true")
    p_body.add_argument("--skip-armv7", action="store_true")
    p_body.add_argument("--skip-windows", action="store_true")
    p_body.add_argument("--strict", action="store_true")
    p_body.add_argument("--output", type=Path, default=None)

    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8")
    args = parser.parse_args(argv)
    if args.self_test:
        run_self_test()
        return 0
    if not args.cmd:
        parser.print_help()
        return 2

    changelog_text = args.changelog.read_text(encoding="utf-8")
    section = extract_changelog_section(changelog_text, args.tag)
    if args.strict and section is None:
        print(
            f"ERROR: Missing CHANGELOG.md section for '{args.tag}' in {args.changelog}. "
            "Every Vela release MUST include structured release notes in CHANGELOG.md.",
            file=sys.stderr,
        )
        return 1

    if args.cmd == "summary":
        fallback = args.fallback or f"Vela {args.tag}"
        summary = extract_short_summary(changelog_text, args.tag, fallback)
        if args.output:
            args.output.write_text(summary + "\n", encoding="utf-8")
        else:
            print(summary)
        return 0

    rendered = render_github_release_body(
        tag=args.tag,
        build_number=args.build.strip(),
        repo=args.repo,
        changelog_section=section,
        input_notes=args.input_notes,
        is_prerelease=args.prerelease,
        macos_included=not args.skip_macos,
        macos_signed=args.macos_signed,
        android_signed=not args.android_unsigned,
        armv7_included=not args.skip_armv7,
        windows_included=not args.skip_windows,
    )
    if args.output:
        args.output.write_text(rendered, encoding="utf-8")
    else:
        sys.stdout.write(rendered)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
