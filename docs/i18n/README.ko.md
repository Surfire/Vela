<div align="center">

<br />

<img src="../../docs/brand/vela-favicon.svg" width="76" height="76" alt="Vela" />

# Vela

**Android 태블릿이나 스마트폰을 macOS·Windows용 120Hz 메인 화면 유지 보조 디스플레이 및 Zero-VPN 원격 데스크톱으로 변환하세요.**

*순수 Rust `vela-rtc` (`DelayBoundedBbr` (Direct QUIC) / `P2pDelayBoundedCubic` (`iroh` P2P) + `UnifiedRateController` + GCC + 0-RTT Reed-Solomon FEC + 스무스 Pacer + IPv6 듀얼 스택) · LAN / USB-C 네이티브 120Hz 제로카피 · 메인 화면 꺼짐 없는 가상 디스플레이 · `AdaptivePlayoutPacer` · 오픈소스 `vela` CLI / MCP (`vela guide` + L1/L2/L3 액션 래더)*

**[웹사이트](https://surfire.github.io/Vela/)** &nbsp;·&nbsp; **[SKILL.md](../../SKILL.md)** &nbsp;·&nbsp; **[v0.8.0-rc.1](https://github.com/Surfire/Vela/releases/tag/v0.8.0-rc.1)** &nbsp;·&nbsp; **[벤치마크](#실측-벤치마크rd-bench)** &nbsp;·&nbsp; **[아키텍처](../../docs/ARCHITECTURE.md)**

<p>
  <a href="https://github.com/Surfire/Vela/releases/tag/v0.8.0-rc.1"><img src="https://img.shields.io/github/v/release/Surfire/Vela?include_prereleases&style=flat-square&color=0284c7&label=Release" alt="Latest Release" /></a>
  <a href="https://github.com/Surfire/Vela/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/Surfire/Vela/ci.yml?branch=main&style=flat-square&label=CI" alt="CI Status" /></a>
  <img src="https://img.shields.io/badge/Host-macOS_15%2B_(Apple_Silicon)_%7C_Windows_10%2F11_x64-1e293b?style=flat-square" alt="Host Platforms" />
  <img src="https://img.shields.io/badge/Viewer-Android_10%2B_%7C_macOS_%7C_Windows-0f172a?style=flat-square" alt="Viewer Platforms" />
  <a href="../../LICENSE"><img src="https://img.shields.io/badge/License-AGPL--3.0--or--later_%2B_MIT_Protocol-16a34a?style=flat-square" alt="AGPL-3.0-or-later + MIT Protocol" /></a>
</p>

<sub>
<a href="../../README.md">English</a> ·
<a href="README.zh-CN.md">简体中文</a> ·
<a href="README.zh-TW.md">繁體中文</a> ·
<a href="README.ja.md">日本語</a> ·
<b>한국어</b> ·
<a href="README.de.md">Deutsch</a> ·
<a href="README.fr.md">Français</a> ·
<a href="README.es.md">Español</a> ·
<a href="README.pt-BR.md">Português</a>
</sub>

<!-- UPCOMING_DEMO_20S_SLOT: 20초 실기기 데모 영상(docs/assets/demo-20s.mp4). Cut 1: 동일 머신·동일 손실 WAN 분할 비교(0-RTT RS FEC 부드러움 + 스크롤 정지 즉시 텍스트 선명화). Cut 2: 120Hz 제로카피 가상 보조 디스플레이 회전, 네이티브 모바일 터치/IME, 생체 인증 잠금 해제 및 4초 Vela Pro Live 프리뷰. -->

</div>

<br />

> 기존 원격 데스크톱은 대륙 간 WAN에서 패킷 하나만 손실되어도 240 ms 재전송 대기 프리징이 발생하거나, 태블릿 확장 시 메인 모니터가 꺼지거나, 별도 VPN 메시 구축을 강요하곤 합니다.
>
> **Vela는 계정 없음·텔레메트리 없음·필수 VPN 없는 네이티브 Rust 원격 디스플레이 및 데스크톱 도구입니다.** LAN 및 USB-C에서는 메인 화면을 유지한 채 최대 120Hz 제로카피로 동작하며, 손실이 있는 5G·장거리 WAN에서는 순수 Rust **`vela-rtc`** 엔진(`DelayBoundedBbr` (Direct QUIC) / `P2pDelayBoundedCubic` (`iroh` P2P) + `UnifiedRateController` + GCC + **0-RTT Reed-Solomon FEC** + 스무스 Pacer + IPv6 듀얼 스택, RFC 9000 **`1200 B` 터널 하한 고정**)이 0 ms 만에 손실 패킷을 로컬 복원합니다.

---

## 빠른 시작

AI 코딩 에이전트에게 설치와 검증을 맡기세요:

```text
Read https://surfire.github.io/Vela/SKILL.md and set up Vela on this machine.
```

### 다운로드 (404 방지 채널 안내)

모든 릴리스는 `SHA256SUMS.txt` 및 Ed25519 서명 업데이트 매니페스트(`*.json.sig`)를 포함합니다.

| 플랫폼 | 요구 사양 | **`v0.8.0-rc.1` 프리릴리스** *(배포 중 — `vela-rtc` & `vela` CLI/MCP 포함)* | **Stable GA 채널** *(Pre-GA 404 방지 링크)* |
| :--- | :--- | :--- | :--- |
| **macOS** (Host + Desktop Viewer + `vela` CLI) | macOS 15.0+ (Apple Silicon) | [`Vela-macos-arm64.dmg`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-macos-arm64.dmg) · [`.zip`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-macos-arm64.zip) | `brew install --cask --no-quarantine surfire/tap/vela`<br />[`Latest Stable (.dmg)`](https://github.com/Surfire/Vela/releases/latest/download/Vela-macos-arm64.dmg) |
| **Windows** (Host + Desktop Viewer) | Windows 10 (2004+) / 11 (x64) | [`Vela-0.8.0-rc.1-win64-setup.exe`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-0.8.0-rc.1-win64-setup.exe) · [`Portable .zip`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-windows-x64-portable.zip) | [`Latest Stable 페이지`](https://github.com/Surfire/Vela/releases/latest) · [`Portable .zip`](https://github.com/Surfire/Vela/releases/latest/download/Vela-windows-x64-portable.zip) |
| **Android** (스마트폰 / 태블릿 / 폴더블) | Android 10+ (`arm64-v8a`) | [`Vela-android-arm64.apk`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-android-arm64.apk) | [`Latest Stable (.apk)`](https://github.com/Surfire/Vela/releases/latest/download/Vela-android-arm64.apk) |

> **macOS Gatekeeper 및 권한 유지 안내**:  
> 커뮤니티 macOS 빌드는 Ad-hoc 서명되어 있습니다. `.dmg`에서 `/Applications`로 복사한 뒤 최초 실행 전 한 번 실행하세요:
> ```sh
> xattr -dr com.apple.quarantine /Applications/VelaHost.app
> ```
> 앱 내 업데이트 후에도 화면 기록 및 손쉬운 사용 권한을 유지하려면 `./scripts/setup-local-signing.sh`를 한 번 실행해 로컬 영구 서명 인증서를 생성하세요.

---

## 아키텍처: `vela-rtc`, Zero-VPN 전송 및 오픈소스 Remote Computer Use

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/assets/architecture-zero-vpn-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="../../docs/assets/architecture-zero-vpn-light.svg" />
  <img src="../../docs/assets/architecture-zero-vpn-dark.svg" width="900" alt="Vela v0.8 아키텍처 다이어그램" />
</picture>
</div>

<br />

- **순수 Rust `vela-rtc` 적응형 미디어 엔진**: `DelayBoundedBbr` (Direct QUIC) / `P2pDelayBoundedCubic` (`iroh` P2P) + `UnifiedRateController` + GCC + **0-RTT Reed-Solomon FEC** + 스무스 마이크로버스트 Pacer + **IPv6 듀얼 스택**. RFC 9000 **`1200 B` 하한**으로 터널 멈춤을 방지하며 LAN/USB-C에서는 무부하 `StreamPerFrame`을 사용합니다.
- **네이티브 120Hz 제로카피 및 메인 화면 유지 가상 디스플레이**: macOS `CGVirtualDisplay`(`60s` 클로즈드 GOP + 스크롤 정지 선명화), Windows 안정화 VDD + 10-bit HDR PQ, Android 제로 GC NDK + **`AdaptivePlayoutPacer`**(키보드·백그라운드 복귀·화면 회전 부드러운 복구).
- **오픈소스 Remote Computer Use (`vela` CLI + stdio `vela mcp` + `SKILL.md`)**: 읽기 전용 시안 가이드 오버레이(**`vela guide`**), 80ms 서킷 브레이커 AX/UIA 시맨틱 레이어(비밀번호 필드 읽기 전면 차단), **3단계 비침투 액션 래더(L1 백그라운드 시맨틱 / L2 가상 디스플레이 샌드박스 / L3 기본 화면)**, 기본 `dry-run` 및 전역 **`Esc` 두 번 누르기 긴급 정지**.

---

## 비교 및 현재 한계

| 기능 | **Vela v0.8 (AGPL-3.0 + MIT 프로토콜)** | TailRemote v2.1 | Moonlight + Sunshine | Parsec | RustDesk | AnyDesk / TeamViewer |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: |
| **손실 WAN 복구** | **`vela-rtc`** (0-RTT RS FEC + GCC + Pacer) | 커스텀 C WebRTC | UDP RTP/FEC | 독점 BUD | TCP / UDP / 릴레이 | 독점 DeskRT |
| **Zero-VPN 원격 접속** | 내장 `iroh` P2P + IPv6 듀얼 스택 | Tailscale 등 필요 | 수동 포트 / VPN | 클라우드 브로커 | 자체 호스트 / 릴레이 | 클라우드 릴레이 |
| **메인 화면 유지 가상 디스플레이** | macOS 네이티브 + Win VDD (종료 시 자동 복귀) | 헤드리스 macOS | 서드파티 VDD | 유료 Warp | 제한적 | 없음 |
| **USB-C 유선 저지연** | 자동 우선 (`adb reverse`) | 없음 | 수동 테더링 | 없음 | 없음 | 없음 |
| **120Hz 모바일 + 진동** | Android NDK + `AdaptivePlayoutPacer` + 진동 | 브라우저 전용 | 네이티브 + 진동 | Android Beta | 네이티브 (진동 없음) | 네이티브 |
| **Agent CLI / MCP 샌드박스** | `vela` CLI + `mcp` + `vela guide` + L1/L2/L3 | `SKILL.md` 전용 | 없음 | 없음 | 없음 | 없음 |
| **iOS / iPadOS 뷰어** | **미지원** | 모든 브라우저 | 지원 | 없음 | 지원 | 지원 |

- **현재 제한 사항**: iOS/iPadOS 뷰어와 Linux 호스트는 아직 지원하지 않습니다. Windows 가상 디스플레이에는 무료 오픈소스 MTT VDD / SudoVDA, 게임패드 진동에는 `ViGEmBus`가 필요합니다.

---

## 실측 벤치마크 (`rd-bench`)

동일 조건 비교 원칙에 따라 사전 인코딩 전송 시뮬레이션이나 임의 수치는 타 앱 비교표에 혼용하지 않습니다. 미수정 [`LewisOrton/remote-desktop-benchmark`](https://github.com/LewisOrton/remote-desktop-benchmark)를 사용한 동일 하드웨어·동일 네트워크 실화면 캡처(**Vela v0.8** vs **TailRemote v2.1**, **Moonlight**, **Parsec**, **RustDesk**, **AnyDesk**)가 현재 진행 중이며, 완료 시 40 Mbps 원본 녹화, 전체 재현 명령어 및 `SHA256SUMS.txt`와 함께 공개할 예정입니다.

<!-- UPCOMING_RDBENCH_SVG_SLOT: 실측 결과 공개 후 docs/assets/benchmark-template-{dark,light}.svg 복원
<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/assets/benchmark-template-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="../../docs/assets/benchmark-template-light.svg" />
  <img src="../../docs/assets/benchmark-template-dark.svg" width="900" alt="Vela v0.8 기능 비교 및 rd-bench 슬롯" />
</picture>
</div>
-->

---

## Vela Pro Live *(선택형 상용 컴패니언 · 프리뷰)*

`Surfire/Vela`는 120Hz 가상 디스플레이, 순수 Rust `vela-rtc`, Zero-VPN 전송, `vela` CLI/MCP 기반을 모두 오픈소스로 제공합니다. Apple Silicon 로컬(또는 BYOK) 실시간 음성+비전 데스크톱 코파일럿(macOS 노치 HUD 등)에 관심이 있다면 [Vela 웹사이트](https://surfire.github.io/Vela/)의 **Vela Pro Live** 프리뷰를 확인하세요 *(사전 안내는 웹사이트에서 추후 공개됩니다)*.

---

## Surfire의 다른 오픈소스

- **[Lumen](https://github.com/Surfire/Lumen)** — macOS·Windows용 네이티브 Rust 밀리초 전체 디스크 검색, 열기/저장 퀵 스위치, PDF 하이라이트 및 무료 오프라인 AI (MIT).

---

## 라이선스 및 상표권

- **코어 엔진 및 앱 (`v0.8+`)**: **[GNU AGPL-3.0-or-later](../../LICENSE)** (독점 임베딩·상용 재배포를 위한 **상용 듀얼 라이선스** 제공).
- **프로토콜·스킬·문서**: `vela-protocol`, `SKILL.md`, 문서는 **MIT License**를 유지하며 `v0.1–v0.7.x` 이전 버전도 영구적으로 **MIT License**입니다.
- **상표권 고지**: 라이선스는 소스 코드에만 적용되며 "Vela" 명칭과 공식 로고 자산은 공식 릴리스 전용입니다.
