# 보안 정책

## 지원 버전

qualgate는 컨테이너 이미지(`cicd/task/qualgate:<버전>`)로 배포합니다. 보안 수정은 최신 0.2.x 패치 버전에만 넣습니다.

| 버전 | 보안 수정 | 지원 종료 |
| --- | --- | --- |
| 0.2.x 최신 (현재 0.2.0) | 예 | 다음 패치 버전이 나올 때 |
| 0.2.x 이전 패치, 0.1.x | 아니요 | 최신 버전으로 올려 주세요 |

## 지원 범위

- qualgate 바이너리(`/usr/local/bin/qualgate`)와 그 의존 크레이트
- 기본 규칙(`rules/`)
- 이미지의 alpine 기본 패키지(`git`, `ca-certificates`, busybox, openssl 등). 취약점이 고쳐진 alpine 이미지가 나오면 바탕 이미지 digest를 올려 새 패치 버전을 냅니다.

지원 범위에 들지 않는 것:

- `opengrep` 바이너리. 외부 릴리스를 서명 검증 후 그대로 넣은 것이라, 취약점은 [opengrep 프로젝트](https://github.com/opengrep/opengrep)에 알려 주세요.

## 취약점 신고

취약점은 공개 이슈나 PR에 올리지 마세요. 이 저장소의 **Security** 탭에서 **Report a vulnerability**(GitHub 비공개 취약점 신고)로 알려 주세요.

신고를 받으면 영업일 5일 안에 회신합니다.

신고에 넣어 주시면 좋은 내용:

- 영향받는 이미지 태그, 또는 이미지의 `org.opencontainers.image.revision` 라벨 값
- 재현 방법(설정 파일, 명령, 입력 저장소 구조 등)
- 예상되는 영향(정보 노출, 권한 상승, 보고서 위변조 등)

## 보안 권고 공개

수정본을 배포한 뒤 이 저장소의 GitHub Security Advisories에 권고를 공개합니다. 권고에는 영향 버전, 고친 버전, CVE 번호(있으면), 임시 대응 방법을 넣습니다.

## 이미지 취약점 점검

- 릴리스 바이너리는 `cargo auditable build`로 빌드하므로 크레이트 목록이 바이너리의 `.dep-v0` 섹션에 들어 있습니다. `trivy image`와 `cargo audit bin /usr/local/bin/qualgate`로 크레이트 취약점까지 볼 수 있습니다.
- `opengrep` 바이너리에는 이런 정보가 없어서, 이미지 스캔 결과에 나오지 않습니다.
- 바탕 이미지는 재현성을 위해 digest로 고정합니다.
