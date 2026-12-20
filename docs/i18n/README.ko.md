<div align="center">

<br />

<img src="../../docs/brand/vela-favicon.svg" width="76" height="76" alt="Vela" />

# Vela

**메인 화면 꺼짐 없이, VPN 없이, 불안정한 해외망에서도 부드러운 오픈소스 보조 디스플레이 & 원격 데스크톱.**

*계정 없음, 구독 없음, 블랙 스크린 없음. USB-C, Wi-Fi, 일반 인터넷으로 스마트폰·태블릿·노트북을 120Hz 네이티브 확장 화면으로 전환하세요. 마우스를 빼앗지 않고 가상 화면에서 동작하는 오픈소스 AI 원격 제어도 기본 탑재했습니다.*

**[웹사이트](https://surfire.github.io/Vela/)** &nbsp;·&nbsp; **[검증된 벤치마크](#검증된-벤치마크)** &nbsp;·&nbsp; **[빠른 시작](#빠른-시작)** &nbsp;·&nbsp; **[내부 구조](#내부-구조)** &nbsp;·&nbsp; **[SKILL.md](../../SKILL.md)** &nbsp;·&nbsp; **[v0.8.0-rc.1](https://github.com/Surfire/Vela/releases/tag/v0.8.0-rc.1)**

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

</div>

<br />

- **지연 없는 즉시 패킷 복구** — 다른 도구는 패킷이 손실되면 재전송을 기다리며 슬라이드쇼처럼 멈추지만, Vela는 0 ms 로컬 복구(0-RTT 오류 정정)로 대륙 간 회선에서도 매끄럽고 스크롤을 멈추자마자 글자가 선명해집니다.
- **메인 화면 꺼짐 없는 120Hz 가상 보조 디스플레이** — USB-C나 Wi-Fi에서 네이티브 120Hz 저지연으로 동작하며, 스마트폰·태블릿 비율에 맞춰 자동 생성되고 회전 시에도 꺼지지 않으며 연결 종료 시 창이 원래 화면으로 복귀합니다.
- **모바일·태블릿 전용 조작 경험** — Mac급 멀티핑거 터치패드 제스처, 클립보드를 건드리지 않는 한글/중국어·음성 직접 입력, 듀얼 진동 게임패드, 지문/얼굴 인식 원격 PC 잠금 해제.
- **마우스를 빼앗지 않는 오픈소스 AI 원격 제어** — Antigravity / Claude Code / Codex를 한 문장으로 연결하세요. 격리된 가상 화면에서 먼저 작업하며 읽기 전용 안내 오버레이, 비밀번호 하드웨어 차단, 더블 `Esc` 즉시 정지를 제공합니다.

---

## 검증된 벤치마크

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/assets/benchmark-template-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="../../docs/assets/benchmark-template-light.svg" />
  <img src="../../docs/assets/benchmark-template-dark.svg" width="900" alt="Vela v0.8 벤치마크: 240ms + 2% 손실 WAN 비교 및 검증 지표" />
</picture>
</div>

<br />

### Vela v0.8 검증 실측 결과

[`scripts/run-vela-rtc-rdbench.py`](../../scripts/run-vela-rtc-rdbench.py) 및 공개 GitHub Actions [`soak.yml` Run `50453302776`](https://github.com/Surfire/Vela/actions/runs/50453302776)으로 재현할 수 있습니다.

| 시나리오 | 검증 결과 | 비고 |
| :--- | :--- | :--- |
| **LAN 120Hz (`lan_120`) / USB-C 90s 소크** | **119.77 fps** / **120.0 fps** | 0% 미복구 · 47.3 Mbps · 최대 간격 11.8 ms · `0.69–0.81 ms` RTT |
| **LAN 60Hz (`lan_60`)** | **59.95 fps** | 0% 드롭 |
| **지역 WAN (`150ms + 1% 손실`)** | **57.18 fps** | 0 미복구 프레임 |
| **대륙 간 WAN (`240ms + 2% 손실`)** | **56.27 fps** | 0 미복구 프레임 |
| **대륙 간 WAN (`240ms + 3% 손실`)** | **54.45 fps** | 0 미복구 프레임 |
| **실제 중국↔LA Telecom IPv6** (~298–310ms RTT + 통신사 제한, 3.5 Mbps 720p60) | **47.81 fps** (기존 6.33 fps 대비 **7.6×**) | **157.8 ms** p50 지연 (32,044 ms 대비 **203×** 단축) |
| **클라우드 60s 5.11% 손실 + 40–80ms 지터 소크** | **2/2 PASS** | 3,272 프레임 · 최대 간격 `303.1 ms` (Run `50453302776`) |

### 공개 참고 비교 (`240ms + 2% 손실` 대륙 간 WAN)

| 도구 | 출력 FPS (`240ms + 2%`) | 비고 |
| :--- | :---: | :--- |
| **Vela v0.8 (`vela-rtc`, Chaos Proxy\*)** | **56.27 fps** | 0 미복구 · 실제 중국↔LA IPv6 **47.81 fps** & USB/LAN **120.0 fps** |
| **TailRemote v2.1†** | **53.2 fps** | LAN 56.1 fps (6.5% 드롭) |
| **Moonlight + Sunshine†** | **49.3 fps** | 공개 `rd-bench` |
| **Parsec†** | **45.8 fps** | 11회 심각한 멈춤 |
| **RustDesk†** | **33.0 fps** | 공개 `rd-bench` |
| **Windows RDP†** | **21.0 fps** | 공개 `rd-bench` |
| **AnyDesk / TeamViewer / Chrome RD†** | **11–13 fps** | 손실 시 슬라이드쇼화 |

> **측정 방법 투명 공개:**  
> **\*** Vela `56.27 fps`(`240ms / 2%`) 및 `119.77 fps`(LAN)는 오픈소스 Chaos Proxy([`scripts/run-vela-rtc-rdbench.py`](../../scripts/run-vela-rtc-rdbench.py))를 통한 실제 암호화 QUIC + H.264 측정치이며, `47.81 fps`는 실제 ~300ms 중국↔로스앤젤레스 Telecom IPv6 측정치입니다.  
> **†** 경쟁사 수치는 투명한 참고를 위해 TailRemote의 공개 `rd-bench` 실화면 캡처 결과를 인용했습니다. 동일 기기·동일 네트워크 무편집 비교 영상은 `v0.8.0-rc.2+`로 촬영 중입니다.

---

## 실사용 비교

| 중요 항목 | **Vela v0.8** | TailRemote v2.1 | Parsec / Moonlight | RustDesk / AnyDesk / TeamViewer / RDP |
| :--- | :---: | :---: | :---: | :---: |
| **약한 네트워크 & 패킷 손실** | 0 ms 로컬 복구 (**56.27 fps** @ 240ms/2%) | 53.2 fps (0-RTT FEC 없음) | 45.8–49.3 fps (Parsec 11회 멈춤) | 11–33 fps (슬라이드쇼화) |
| **VPN 없는 원격 연결** | VPN 불필요 · P2P & IPv6 내장, 계정 없음 | Tailscale / VPN 필수 | Moonlight는 VPN/포트, Parsec은 클라우드 | 클라우드 릴레이·계정·자체 서버 |
| **블랙 스크린 없는 보조 화면** | 기기 비율 자동 일치, 메인 유지, 자동 복귀 | 헤드리스 macOS 전용 | 블랙 스크린·비율 오차 (Parsec 유료 Warp) | 기본 적응형 가상 화면 없음 |
| **120Hz 유선 USB-C** | 자동 우선 (**120.0 fps**) | 없음 | 자동 우선 없음 | 없음 |
| **모바일 입력 & 터치** | Mac 제스처, 직접 입력/음성, 듀얼 진동, 지문 해제 | 브라우저 전용 | 모바일 입력 불편 | 축소된 데스크톱 UI, 진동 없음 |
| **오픈소스 AI 원격 제어** | 내장 CLI + MCP, 가상 화면 샌드박스, 더블 `Esc` | 설치 스크립트만 | 없음 | 없음 |
| **비용·개인정보** | 무료 · AGPL-3.0 + MIT 프로토콜 · 텔레메트리 없음 | 무료 · AGPL-3.0 | Moonlight GPL · Parsec 유료 플랜 | 계정 제한·구독·유료 라이선스 |

- **현재 제한 사항**: iOS/iPadOS 뷰어와 Linux 호스트는 아직 지원하지 않습니다. Windows 가상 디스플레이에는 무료 오픈소스 [MTT VDD](https://github.com/VirtualDrivers/Virtual-Display-Driver/releases) / SudoVDA, 게임패드 진동에는 `ViGEmBus`가 필요합니다.

---

## 빠른 시작

AI 코딩 에이전트에게 설치와 검증을 맡기세요:

```text
Read https://surfire.github.io/Vela/SKILL.md and set up Vela on this machine.
```

### 다운로드 (404 방지 채널 안내)

모든 릴리스는 `SHA256SUMS.txt` 및 Ed25519 서명 업데이트 매니페스트(`*.json.sig`)를 포함합니다.

| 플랫폼 | 요구 사양 | **`v0.8.0-rc.1` 프리릴리스** *(배포 중)* | **Stable GA 채널** *(Pre-GA 404 방지)* |
| :--- | :--- | :--- | :--- |
| **macOS** (Host + Desktop Viewer + `vela` CLI) | macOS 15.0+ (Apple Silicon) | [`Vela-macos-arm64.dmg`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-macos-arm64.dmg) · [`.zip`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-macos-arm64.zip) | `brew install --cask --no-quarantine surfire/tap/vela`<br />[`Latest Stable (.dmg)`](https://github.com/Surfire/Vela/releases/latest/download/Vela-macos-arm64.dmg) |
| **Windows** (Host + Desktop Viewer) | Windows 10 (2004+) / 11 (x64) | [`Vela-0.8.0-rc.1-win64-setup.exe`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-0.8.0-rc.1-win64-setup.exe) · [`Portable .zip`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-windows-x64-portable.zip) | [`Latest Stable 페이지`](https://github.com/Surfire/Vela/releases/latest) · [`Portable .zip`](https://github.com/Surfire/Vela/releases/latest/download/Vela-windows-x64-portable.zip) |
| **Android** (스마트폰 / 태블릿 / 폴더블) | Android 10+ (`arm64-v8a`) | [`Vela-android-arm64.apk`](https://github.com/Surfire/Vela/releases/download/v0.8.0-rc.1/Vela-android-arm64.apk) | [`Latest Stable (.apk)`](https://github.com/Surfire/Vela/releases/latest/download/Vela-android-arm64.apk) |

> **macOS Gatekeeper 및 권한 유지**: 수동 DMG 설치 후 `xattr -dr com.apple.quarantine /Applications/VelaHost.app`을 한 번 실행하세요. `./scripts/setup-local-signing.sh`를 한 번 실행하면 업데이트 후에도 권한을 유지할 수 있습니다.

---

## 내부 구조

상세 설계는 [`docs/ARCHITECTURE.md`](../../docs/ARCHITECTURE.md)에서 확인할 수 있습니다.

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../docs/assets/architecture-zero-vpn-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="../../docs/assets/architecture-zero-vpn-light.svg" />
  <img src="../../docs/assets/architecture-zero-vpn-dark.svg" width="900" alt="Vela v0.8 아키텍처 다이어그램" />
</picture>
</div>

<br />

- **순수 Rust `vela-rtc` 전송·혼잡 제어**: **`DelayBoundedBbr`**(Direct QUIC `quinn`) / **`P2pDelayBoundedCubic`**(`iroh` P2P) + **`UnifiedRateController`** + 폐루프 **GCC** + **0-RTT Reed-Solomon FEC** + **`2.0 ms` Micro-Burst Pacer** + **IPv6 듀얼 스택** + RFC 9000 **`1200 B` 하한**(PMTUD 끔). LAN/USB-C에서는 **`StreamPerFrame`**을 유지합니다.
- **120Hz 제로카피 & 가상 디스플레이**: macOS **`CGVirtualDisplay`**(`60s` closed-GOP + 스크롤 정지 선명화), Windows 안정화 VDD + 10-bit HDR PQ(BT.2020), Android 제로 GC NDK **`AMediaCodec`** + **`AdaptivePlayoutPacer`** + `libaaudio.so`.
- **입력 엔진·주변기기·생체 인증 볼트**: Touchpad Gestures 2.0, **`rolling-sentinel`** CJK/음성 IME, 듀얼 진동 컨트롤러(Windows `ViGEmBus`), **`AndroidKeyStore`** + **`BiometricPrompt`** 잠금 해제.
- **오픈소스 Remote Computer Use (`vela` CLI + stdio `vela mcp` + `SKILL.md`)**: 읽기 전용 시안 오버레이(**`vela guide`**), **`80ms` 서킷 브레이커 AX/UIA 시맨틱 트리**(비밀번호 읽기 차단), **3단계 액션 래더(L1 백그라운드 / L2 가상 화면 샌드박스 / L3 기본 화면)**, 기본 **`dry-run`**, 전역 **더블 `Esc` 긴급 정지**.

---

## Vela Pro Live *(선택형 상용 컴패니언 · 프리뷰)*

`Surfire/Vela`는 120Hz 보조 화면, `vela-rtc`, Zero-VPN 전송, `vela` CLI/MCP 기반을 모두 오픈소스로 제공합니다. Apple Silicon 로컬(또는 BYOK) 실시간 음성+비전 코파일럿은 [Vela 웹사이트](https://surfire.github.io/Vela/)에서 추후 공개됩니다.

---

## Surfire의 다른 오픈소스

- **[Lumen](https://github.com/Surfire/Lumen)** — macOS·Windows용 네이티브 Rust 밀리초 전체 디스크 검색, 열기/저장 퀵 스위치, PDF 하이라이트 및 무료 오프라인 AI (MIT).

---

## 라이선스 및 상표권

- **코어 엔진 및 앱 (`v0.8+`)**: **[GNU AGPL-3.0-or-later](../../LICENSE)** (대응 소스 및 빌드 안내는 [SOURCE.md](../../SOURCE.md), **상용 듀얼 라이선스** 제공).
- **프로토콜·스킬·플러그인 템플릿·문서**: `vela-protocol` ([`core/vela-protocol/LICENSE`](../../core/vela-protocol/LICENSE)), [`SKILL.md`](../../SKILL.md), 플러그인 템플릿, 문서 및 `v0.1–v0.7.x` 이전 버전은 영구적으로 **[MIT License](../../LICENSE-MIT)**입니다.
- **상표권 고지**: 라이선스는 소스 코드에만 적용되며 "Vela" 명칭과 공식 로고 자산은 공식 릴리스 전용입니다.
