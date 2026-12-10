# Alfred Server Monitor (`srvmon`)

[![CI](https://github.com/CreamNuts/alfred-server-monitor/actions/workflows/ci.yml/badge.svg)](https://github.com/CreamNuts/alfred-server-monitor/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/CreamNuts/alfred-server-monitor)](https://github.com/CreamNuts/alfred-server-monitor/releases)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

[English](README.md) | 한국어

Rust 기반 on-demand 백그라운드 daemon + **Alfred 6 Native UI (`Alfred UI Toolkit`)**로 멀티 서버 **GPU**, **System (CPU · RAM · Disk · Load · Uptime)** 현황과 **SSH 런처**를 하나의 Alfred 창에 통합한 모니터링 도구입니다.

![GPU Monitor 탭](docs/screenshots/gpu-tab.png)

## 스크린샷

| System Monitor (`sys` / `⌘2`) | SSH Launcher (`ssh` / `⌘3`) |
| :---: | :---: |
| ![System Monitor 탭](docs/screenshots/sys-tab.png) | ![SSH Launcher 탭](docs/screenshots/ssh-tab.png) |

## 사용법

Alfred에서 키워드를 입력하면 Enter 없이 바로 열리며, 창 내부에서 `⌘1` / `⌘2` / `⌘3`으로 즉시 전환됩니다.

- **GPU Monitor (`gpu` / `⌘1`)**: 8칸 이진 `grid` 랙 패킹(`Optimal` 자동 최적 배치 또는 `Priority` 사용자 순서), GPU별 VRAM 바·점유 사용자·프로세스 요약 표시. CPU 전용 Linux 서버는 자동으로 2칸 `[CPU][RAM]` 카드로 표시됩니다.
- **System Monitor (`sys` / `⌘2`)**: 모니터링 대상 전체 서버를 균일 4칸 카드(`4+4`, 한 줄 2서버)로 표시하며 `[CPU]` · `[RAM]` · `[DSK]` · `[GPU / SWP / UP]` 4타일과 Load 1/5/15m, Swap, Disk `/`, Uptime 상세를 제공합니다.
- **SSH Launcher (`ssh` / `⌘3`)**: `~/.ssh/config` + `Include`만 `<10ms`로 깔끔하게 로드(`known_hosts` 잡음 제외). daemon이 warm 상태면 실시간 GPU / CPU / RAM / Disk 배지를 함께 표시하며(cold 진입 시 daemon을 깨우지 않음), **Manage (`⌘E`) → Edit (`⌘I`)**에서 원자적(`0600`) 호스트 수정과 `ssh -G` 검증 롤백을 지원합니다.

세 탭의 호출 키워드(`gpu`, `sys`, `ssh`)와 글로벌 Hotkey는 Alfred Preferences → Workflows → **Alfred Server Monitor** → **Configure Workflow…**에서 자유롭게 변경할 수 있습니다.

## 주요 특징

- **단일 창 3-탭 통합 (`⌘1` GPU · `⌘2` System · `⌘3` SSH)**: 깜빡임 없는 즉각적 탭 전환과 서버 행 수·상세 줄 수에 맞춘 동적 창 높이(`window.resize`).
- **단일 read-only SSH 라운드트립**: 한 번의 명령으로 `/proc/stat`, `/proc/meminfo`, `/proc/loadavg`, `df -P -k /`, `/proc/uptime` 및 선택적 `nvidia-smi`/`ps`를 수집하며, daemon 메모리 내 직전 샘플과 `/proc/stat` delta로 `sleep` 없이 실시간 CPU%를 계산합니다.
- **On-demand auto-spawn + idle auto-exit daemon**: 재부팅 시 자동 실행 없음(`launchd` 미등록). `gpu`/`sys` 조회 시에만 자동 기동되어 OpenSSH `ControlMaster` 연결을 warm 상태로 유지하고, 60분 유휴 시 소켓을 정리하고 자동 종료됩니다.
- **키보드 중심 2D 탐색**:
  - 초기 진입 시 검색창 포커스 (`←`/`→` 텍스트 편집, 검색어 입력 후 `↩` 시 첫 매칭 서버 즉시 SSH 접속)
  - `↓`로 서버 카드 포커스 이동, `↑`/`↓`/`←`/`→`로 카드 선택, 최상단 행에서 `↑`(또는 `⌘F`)로 검색창 복귀
  - `↩` / 더블클릭: iTerm2(또는 Terminal) 새 탭 접속 (`⌘↩` 새 창, `⌘C` `ssh <host>` 복사)
  - `⌘R` 새로고침 · `⌘E` Servers / Manage · `⌘N` 새 SSH 호스트 추가 · `Esc` 닫기
- **기본 보안 설계**:
  - 런타임 디렉토리(`~/.cache/srvmon`) `0700` / Unix socket `0600` + `getpeereid` same-UID 검증
  - `BatchMode=yes`, `StrictHostKeyChecking=yes`, `--` 옵션 구분자, 고정 read-only 원격 명령
  - 평문 credential 저장 0 (`ssh-agent` / macOS Keychain 위임), 메모리 전용 캐시

## 요구 사항

- **macOS** (Apple Silicon / Intel 공용 Universal Binary)
- **Alfred 6** + **Powerpack** (Alfred 6 Native UI Toolkit 사용)
- OpenSSH 키 인증(`~/.ssh/config` + `ssh-agent`)으로 접속 가능한 원격 Linux 서버
- 선택: GPU 서버의 `nvidia-smi` (CPU 전용 Linux 서버는 없어도 정상 동작)

## 설치 방법

### 방법 1: `.alfredworkflow` 릴리즈 다운로드 (권장)

1. [Releases](https://github.com/CreamNuts/alfred-server-monitor/releases) 페이지에서 **`Alfred-Server-Monitor.alfredworkflow`**를 다운로드합니다.
2. 파일을 더블클릭해 **Alfred 6**로 가져옵니다.
3. **macOS Gatekeeper 안내** (Apple Developer ID 공증 전): 처음 실행 시 미서명 바이너리 경고가 뜨면 워크플로우 폴더의 quarantine 속성을 한 번 해제하세요.
   ```bash
   xattr -dr com.apple.quarantine "$HOME/Library/Application Support/Alfred/Alfred.alfredpreferences/workflows"/*alfred-server-monitor*
   ```
   또는 아래 소스 빌드 방식을 사용하면 Gatekeeper 경고 없이 바로 실행됩니다.

### 방법 2: 소스에서 직접 빌드 & 설치

Rust(`rustup` / `cargo`)가 설치되어 있다면:

```bash
git clone https://github.com/CreamNuts/alfred-server-monitor.git
cd alfred-server-monitor
./scripts/install.sh
```

배포용 `.alfredworkflow` 패키징:

```bash
./scripts/package.sh            # 현재 아키텍처
./scripts/package.sh --universal # arm64 + x86_64 Universal
```

## CLI 사용

`srvmon`은 Alfred 없이 터미널에서도 단독 실행할 수 있습니다.

```bash
srvmon ls          # 선택된 서버 GPU + CPU/RAM/Disk 현황 출력
srvmon ls -r       # 강제 새로고침
srvmon hosts       # ~/.ssh/config 호스트 및 선택 여부 확인
srvmon status      # daemon 상태 확인
srvmon stop        # daemon 종료 및 ControlMaster 소켓 정리
srvmon audit       # ~/.ssh 및 런타임 소켓 권한 점검
```

## 설정 경로

- 앱 설정 (`0600`): `~/.config/alfred-server-monitor/config.json`
- 런타임 소켓 및 OpenSSH `ControlMaster` (`0700`): `~/.cache/srvmon/`
- `⌘N`으로 추가한 호스트 (`0600`): `~/.ssh/config.d/srvmon.conf`

## 라이선스

[MIT](LICENSE)
