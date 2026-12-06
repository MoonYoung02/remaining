# remaining

[English](README.md) | 한국어

AI 서비스의 남은 사용량을 터미널과 GNOME 상단 바에서 확인하는 도구입니다.

## 어떤 도구인가요?

`remaining`은 Codex, Z.ai, Ollama Cloud 같은 서비스에서 사용량과 초기화 시간을 가져옵니다. 같은 데이터를 다음 세 가지 방식으로 확인할 수 있습니다.

- 터미널 요약 화면
- 스크립트와 다른 프로그램에서 사용할 수 있는 JSON
- Ubuntu GNOME 상단 바의 팝업
- Windows 시스템 트레이 & macOS 메뉴바 데스크톱 앱 (`desktop/app`)

## 지원 서비스

| 서비스 | 확인하는 곳 | 가져오는 정보 |
| --- | --- | --- |
| Codex | ChatGPT 사용량 API | 5시간, 주간, 모델별 한도, 리셋 크레딧 |
| Claude | Claude Code OAuth 사용량 API | 구독 플랜, 5시간, 주간, 모델별 한도, 추가 사용액 |
| Z.ai | Z.ai quota API | 5시간, 주간, 월간 도구 |
| Ollama Cloud | Ollama 웹 세션 | 5시간 또는 시간 단위 세션, 주간 |
| OpenCode Go | Go Usage API (`opencode-go` 키) | 5시간, 주간, 월간; 로컬 기록은 추정치 |
| MiniMax | Token/Coding Plan API | 5시간, 주간 |
| Antigravity | Language Server / CloudCode API | Gemini 및 3P 모델 5시간, 주간 한도 |
| Devin | Devin 계정 서비스(Devin CLI 세션) | 일간, 주간, 크레딧 잔량, 온디맨드 잔액 |

Codex, Z.ai, Ollama Cloud, OpenCode Go, Antigravity, Devin이 기본으로 켜져 있습니다. 로그인 정보가 없거나 서비스가 응답을 거부하면 해당 서비스는 `auth_required`로 표시됩니다. 목록에 있다고 해서 해당 서비스를 구독하고 있다고 판단하지는 않습니다.

### Claude 계정 여러 개

계정마다 한 번만 로그인하면 그 뒤로는 `remaining`이 로그인을 알아서 유지합니다.

```sh
remaining account add claude              # 브라우저에서 Claude 로그인 창이 열립니다
remaining account add claude --name team  # 이름을 직접 정할 때
remaining account list
remaining account login claude team       # 로그인이 끊겼을 때만
remaining account remove claude team
```

계정마다 `~/.local/share/remaining/accounts/claude/<이름>`에 Claude Code 설정 폴더(`CLAUDE_CONFIG_DIR`)가 따로 생깁니다. 이 폴더는 `~/.claude`의 `settings.json`, 스킬, 에이전트, 플러그인을 같이 씁니다. 그 계정으로 Claude Code를 실행하는 `claude-<이름>` 명령도 `~/.local/bin`에 만들어집니다. Claude Code 자체 로그인(`~/.claude`)도 계속 표시되며, 추가한 계정 중 하나와 같으면 하나로 합쳐집니다. 이 로그인은 읽기만 하고 갱신하지 않으므로 실행 중인 `claude` 세션이 로그아웃되지 않습니다. GNOME 확장에서는 설정 → Accounts의 **Add** 버튼으로 추가할 수 있습니다.

### Antigravity (agy) 계정 여러 개

```sh
remaining account add antigravity               # 별칭: gemini, agy
remaining account login antigravity side        # 다시 로그인할 때
remaining account remove antigravity side
```

agy는 OS 키링에 로그인 하나만 저장하므로, 추가한 계정마다 `~/.local/share/remaining/accounts/antigravity/<이름>` 아래에 별도 HOME을 두고 연결되지 않는 D-Bus 주소를 넘겨 토큰이 `<home>/.gemini/antigravity-cli/antigravity-oauth-token`에 저장되게 합니다. 나머지 항목은 원래 홈으로 연결됩니다(`~`와 `~/.config`의 항목 중 `~/.config/antigravity` 제외, 그리고 `~/.gemini`의 `config`(스킬·워크플로·훅·MCP), `GEMINI.md`, knowledge, brain, conversations, history, settings). agy가 bash로 실행하는 명령은 `BASH_ENV`를 통해 원래 HOME과 D-Bus를 되찾고, 링크도 같은 방식의 `xdg-open` shim으로 열립니다. `agy-<이름>` (또는 `remaining account run antigravity <이름> -- …`)으로 해당 계정의 agy를 실행합니다.

다른 서비스는 기본적으로 계정 하나를 확인합니다. 같은 종류의 계정을 여러 개 보려면 `~/.config/remaining/config.json`에 나열하세요.

```json
{
  "providers": {
    "zai": [
      { "name": "team-a", "api_key_env": "ZAI_TEAM_A_KEY" },
      { "name": "team-b", "api_key_file": "~/.api-zai-team-b" }
    ]
  }
}
```

이름 붙은 계정은 표에 `Z.ai (team-a)`처럼 표시되고, JSON에는 `account`와 고정 키 `key`(`zai:team-a`)가 붙습니다. 서비스별 설정 키는 [provider 문서](docs/providers.md)를 참고하세요.

## 설치하기

### CLI

Rust 1.86 이상이 필요합니다.

```sh
git clone https://github.com/jsut21/remaining.git
cd remaining
cargo install --locked --path .
remaining
```

### GNOME

Ubuntu 24.04와 GNOME Shell 46에서 사용할 수 있습니다. CLI를 먼저 설치한 뒤 확장을 설치합니다.

```sh
./desktop/gnome/install.sh
```

설치하거나 업데이트한 뒤에는 로그아웃 후 다시 로그인해야 새 확장 코드가 적용됩니다. 제거할 때는 다음 명령을 사용합니다.

```sh
./desktop/gnome/uninstall.sh
```

확장 설정까지 지우려면 `--purge-settings`를 추가합니다. 이 명령은 CLI를 삭제하지 않습니다.

### Windows / macOS 데스크톱 앱

Tauri v2 기반의 통합 트레이·메뉴바 앱이 `desktop/app`에 포함되어 있습니다.

- **3가지 표시 옵션 (설정에서 개별 토글)**: 트레이 이중 원형 링 게이지 아이콘, 호버 요약 툴팁 + Flyout 팝업, 바탕화면 상시 표시 미니 플로팅 위젯 *(macOS는 메뉴바 인라인 텍스트 옵션 추가 지원)*.
- **멀티 계정 & 커스터마이징**: 설정 → `Accounts`에서 **`+ Add Claude` / `+ Add Antigravity`** 원클릭 계정 추가, 카드별 사용자 지정 별칭 편집(`✎`), 트레이 대표 계정 고정(Pin), 로그인 시 자동 실행을 지원합니다.
- **Windows Antigravity 멀티 계정**: Windows 자격 증명 관리자(`gemini:antigravity`)를 DPAPI 암호화 저장소와 안전하게 백업·스왑하여 여러 Google 계정의 사용량을 동시에 조회할 수 있습니다(WinGet `agy.exe` 경로 자동 탐색 지원).

```sh
cargo install --locked --path .
cd desktop/app
npm install
npm run tauri build
```

<p align="center">
  <img src="docs/media/remaining-gnome-demo.gif" alt="Remaining GNOME 시연 화면" width="440">
</p>

<p align="center">
  <a href="docs/media/remaining-gnome-demo.mp4">원본 MP4 시연 영상 다운로드</a>
</p>

## 터미널에서 사용하기

```sh
remaining
remaining --json
remaining --json --pretty
remaining --provider codex,zai,ollama
remaining --all
remaining --list-providers
remaining --watch 300
```

브라우저 쿠키는 기본적으로 사용하지 않습니다. Ollama Cloud처럼 웹 세션이 필요한 서비스를 조회하려면 명시적으로 켜야 합니다.

```sh
remaining --browser-cookies
```

사용자 지정 endpoint는 공식 HTTPS 도메인으로 제한되어 있습니다. 목적지를 신뢰하는 경우에만 예외를 허용합니다.

```sh
remaining --provider zai --allow-custom-endpoints
```

전체 옵션은 `remaining --help`에서 확인할 수 있습니다.

## 인증 정보와 개인정보

- 선택한 서비스만 조회합니다.
- 브라우저 쿠키는 지원하는 서비스의 도메인에서만 사용합니다.
- 환경 변수와 서비스별 로컬 인증 파일을 사용할 수 있습니다.
- 터미널 및 JSON 출력에 인증 정보를 넣지 않습니다.
- 일반 HTTP와 인증 정보가 URL에 포함된 endpoint는 거부합니다.
- 브라우저 쿠키는 기본적으로 사용하지 않으며, `--browser-cookies`를 지정해야 사용합니다.

추가 서비스를 켜기 전에 [provider별 인증 방식](docs/providers.md)을 확인하십시오. 버그를 제보할 때 인증 파일이나 가공하지 않은 민감한 출력을 첨부하지 마십시오.

## 알아둘 점

서비스의 대시보드와 값이 잠시 다를 수 있습니다. 캐시, 초기화 시점, 서비스 API 변경이 원인일 수 있습니다.

사용량을 확인할 수 없는 경우 임의로 100% 남았다고 표시하지 않고 `null`로 반환합니다. JSON 결과의 형식은 [schemas/remaining.schema.json](schemas/remaining.schema.json)에 정의되어 있습니다.

이 프로젝트는 아직 초기 단계이며, OpenAI, Anthropic, Z.ai, Ollama, OpenCode 또는 MiniMax와 관련이 없는 비공식 도구입니다.

구현과 provider 관련 문서는 [docs](docs/)에 있습니다.

## 라이선스

MIT 라이선스입니다. 자세한 내용은 [LICENSE](LICENSE)를 확인하십시오.
