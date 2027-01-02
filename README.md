# 바닐라 26.3 지형 대조 묶음 3

기준 코드: `beta` `cf8b079` (패치 0001~0003과 공통 규칙 병합). 묶음 2는 쓰지 않습니다. 다음 작업은 이 저장소의 `beta` 브랜치에서 시작합니다. 이 브랜치는 채점 자료만 담고 있으며 `beta`나 `main`에 병합하지 않습니다.

| 파일 | 내용 |
|---|---|
| `vanilla-12345/` | 시드 12345 정답 (1차 묶음과 같은 청크) |
| `vanilla-12345-other-order/` | 같은 시드, 청크를 부르는 순서만 바꾼 정답 |
| `vanilla-777/` | 시드 777 정답. 튜닝에 쓰지 말고 확인용으로만 사용 |
| `vcmp.rs` | 채점 도구. `STABLE` 옵션 추가 |
| `xhash.rs`, `results/x-base.txt` | 지형이 그대로인지 확인. `T C S B N E` 줄은 같아야 함 |
| `results/base-12345.txt`, `base-777.txt` | 기준 점수, 아직 실행되지 않는 기능과 횟수 |

## 점수 보는 법

바닐라도 청크를 부르는 순서가 바뀌면 같은 시드에서 385청크 중 블록 64,856개가 달라집니다. 그래서 두 정답이 일치하는 블록만 채점하는 `STABLE` 줄을 기준으로 삼습니다. 목표는 0입니다.

```bash
# 저장소 폴더에서 한 번만: 채점 자료를 옆 폴더로 꺼내고 도구를 넣음
git fetch origin tools/worldgen-vanilla-kit
git worktree add --detach ../vanilla-kit FETCH_HEAD
mkdir -p crates/arrow-world/examples
cp ../vanilla-kit/vcmp.rs ../vanilla-kit/xhash.rs crates/arrow-world/examples/   # 커밋하지 말 것
K=../vanilla-kit

export ARROW_OFFICIAL_GENERATED=<server.jar와 reports/가 있는 폴더>
cargo build --release -p arrow-world --example vcmp
STABLE=$K/vanilla-12345-other-order DUMP=base.bin  target/release/examples/vcmp $K/vanilla-12345 12345 > base.txt
STABLE=$K/vanilla-12345-other-order OTHER=base.bin target/release/examples/vcmp $K/vanilla-12345 12345 > new.txt
target/release/examples/vcmp $K/vanilla-777 777 > new777.txt
```

| 단계 | 전체 차이 (12345) | STABLE (12345) | 전체 차이 (777) |
|---|---|---|---|
| 이전 `beta` | 127,772 | 105,722 | 270,656 |
| 0001 | 98,327 | 80,470 | 251,198 |
| 0002 | 81,367 | 63,895 | 232,090 |
| 0003 | 80,465 | 63,047 | 232,040 |
| **공통 규칙 (현재 `beta`)** | **79,355** | **61,939** | **199,726** |

## 이미 들어간 공통 규칙 (다시 만들지 말 것)

- **고정 높이:** `WORLD_SURFACE_WG`와 `OCEAN_FLOOR_WG`는 동굴을 판 직후 값으로 고정. `WorldgenHeights::capture`로 장식 전에 저장하고 `DecorationRegion::with_worldgen_heights`로 넘김. `_WG`가 없는 높이는 지금처럼 실시간 값.
- **가우스 난수:** 바닐라는 한 청크 안에서 기능이 바뀌어도 남은 가우스 값을 버리지 않음. `FeatureRandom::next_gaussian`을 쓸 것.
- **`isSolid`:** `block_props::is_solid`. 공식 서버에서 35,723개 상태를 추출.
- **수치·필터:** 정수 `clamped_normal`, 높이 `very_biased_to_bottom`, `surface_water_depth_filter`.
- **식물:** 버섯, `wildflowers`, `sweet_berry_bush`, `pumpkin`, `lily_of_the_valley`의 생존 규칙과 2칸 식물의 윗칸 규칙.
- **블록 외 결과:** 상자, 스포너, 예약 틱은 `DecorationEffect`로 나감.

## 아직 없는 공통 규칙

- **나무 장식 순서:** `tree_decorators`는 같은 높이의 통나무와 잎을 좌표순으로 돎. 바닐라는 Java `HashSet` 순서를 따르므로 `beehive`, `place_on_ground`, 덩굴의 난수가 어긋날 수 있음. 이 장식들을 구현하기 전에 확인할 것.
- **벌집 내용물:** `beehive`는 `DecorationEffect`에 벌집 항목이 필요함.

## 0004에서 고칠 것

- 공통 규칙 위에 얹으면 63,113 / STABLE 50,175 / 777은 181,044. `broke`는 8,773(12345)과 13,330(777)으로 그대로라 아직 병합하지 않음.
- 전에 의심한 2칸 식물 오류는 해결됐지만 `broke`가 줄지 않았음. **주원인은 아직 모름.** 점토와 이끼가 서로 뒤바뀌는 경우가 많음.
- 오류를 삼키는 `if let Ok(true) = nested_placed`와 `sturdy_face`의 `None => Ok(false)`는 오류를 그대로 올리도록 고칠 것.

## 병합 조건

1. 기능 종류마다 패치 하나. `broke`가 `ok`보다 확실히 적을 것.
2. 시드 777에서도 같은 방향으로 좋아질 것.
3. 공식 데이터에 있는 필드만 읽고, 모르는 값은 오류로 낼 것. 호출하는 곳이 없는 코드는 넣지 않을 것.
4. `cargo fmt`, `clippy -D warnings`, `arrow-world` 테스트 통과.
