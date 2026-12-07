# D&D Pass · program

D&D Pass의 Solana 온체인 프로그램 (Anchor 0.30.1). 서비스 소개와 데모는 [web 저장소 README](https://github.com/BusanSolanaHackathon2026/web)를 보세요.

프로그램 ID (devnet · localnet 공통): `DABmZLwFz58vxPSruSj1DDLjuMJzTPMbFCkWcgiD2bRC` · [devnet Explorer](https://explorer.solana.com/address/DABmZLwFz58vxPSruSj1DDLjuMJzTPMbFCkWcgiD2bRC?cluster=devnet)

## 빌드 · 테스트

web 저장소와 **같은 폴더에 나란히** 받아야 합니다. 테스트가 `../web`의 클라이언트 코드(`src/lib/chain/ddpass.ts`)와 `node_modules`를 씁니다 (`node_modules`는 `../web/node_modules`로의 심볼릭 링크).

```bash
anchor build              # target/deploy/ddpass.so + target/idl/ddpass.json
./scripts/localnet.sh     # 로컬 검증기 + 프로그램 (매번 깨끗한 원장)
node tests/flow.ts        # 데모 흐름 전체를 돌리고 샘플 숫자 검증. 처음 실행 때 keys/ 역할 키 생성
```

`tests/flow.ts`가 확인하는 것: 예약 607,200 · 입항 지급 + D/O 한 트랜잭션 · 같은 D/O 재사용 거절 · 선사 수령 551,230 · 수수료 2,770 · 이자 1,727 · 상환 555,727 · 유동성 풀 예치 → 풀에서 선사로 실제 이체 → 빌려준 돈이 안 돌아오면 전액 인출 거절 → 상환 이자 포함 인출.

## 계정

| 계정 | seed | 내용 |
|---|---|---|
| `Config` | `config` | 관리자와 역할 키(지급 확인·한도 승인·입항 오라클·게이트·수수료 지갑), 원화 스테이블코인 mint, 단계 `phase`, 지급 방식 `settle_mode`, 인정비율, 수수료율, 이율, 데모 시계 `time_offset`, 유동성 풀 지분·빌려준 원금 |
| `Carrier` | `carrier`, 선사 키 | 선사 이름, 무료 보관일, 보관료 요율, 수령·수수료 합계 |
| `Shipper` | `shipper`, 화주 키 | 승인 한도, 락업 금액, 예약·대출 잔액, 연체 수, 자동승인 규칙 |
| `Attestation` | `att`, shipper, 서명 기관 | 여신기관이 서명한 승인 한도 · 유효 여부 · 만기 |
| `Invoice` | `inv`, carrier, B/L, 종류, 순번 | 항목, 예상·확정 금액, 예약, 상태, 지급 내역(draws), 이자, 풀 사용 여부. 추가 청구는 종류 `ADJ` |
| `VesselArrival` | `arr`, 선박 | 입항 오라클이 서명한 입항 시각 |
| `DeliveryOrder` | `do`, invoice | D/O 번호, 보유자, PDF 해시, 반출 여부. 옮기는 instruction이 없어 양도 불가 |
| `LpPosition` | `lp`, 공급자 키 | 유동성 공급자 지분, 예치·인출 합계 |
| 토큰 금고 | `lock`, shipper · `pool_vault` | 화주 락업 금고 · 유동성 풀 금고 (권한은 프로그램 PDA) |

## 지급 방식

- `RECORD` (0~2단계): 여신기관이 체인 밖에서 선사에 지급하고, 지급 확인 서명이 있어야 D/O가 발급됩니다.
- `TRANSFER` (3단계): 유동성 풀 금고에서 선사 토큰 계정으로 원화 스테이블코인을 이체하고, 같은 instruction에서 수수료를 떼고 D/O를 발급합니다. 풀 가치 = 금고 잔액 + 빌려준 원금, 상환 이자는 공급자 몫입니다.
- 관리자 키로 자금을 옮기는 instruction은 없습니다.
- 계산 규칙은 web 저장소의 `src/lib/domain/engine.ts`(mock 엔진)와 같고, 그 엔진이 테스트 기대값입니다.

## devnet 배포

devnet(Agave 4.x)은 Solana CLI 2.1 / `anchor build`가 만드는 SBPF v0 바이너리를 받지 않습니다 (`Detected sbpf_version required by the executable which are not enabled`). devnet용은 Agave 4.x의 `cargo-build-sbf`(기본 SBPF v3)로 빌드합니다. 코드와 `Cargo.lock`은 그대로 씁니다.

```bash
# Agave 4.4.2 릴리스를 받아 둔 경로 예: $AGAVE=~/.local/share/agave-v4.4.2/solana-release/bin
cd programs/ddpass && $AGAVE/cargo-build-sbf && cd ../..     # target/deploy/ddpass.so (SBPF v3)
$AGAVE/solana program deploy target/deploy/ddpass.so \
  --program-id target/deploy/ddpass-keypair.json -u devnet -k keys/admin.json
```

- 업그레이드 권한은 `keys/admin.json`. 프로그램 ID 키(`target/deploy/ddpass-keypair.json`)와 `keys/`는 git에 없으니 따로 보관합니다.
- 프로그램 계정 임대료는 약 1.3 SOL (496KB). 배포 중 같은 크기의 버퍼가 잠시 더 필요합니다.
- v3 빌드는 2.1 검증기(`scripts/localnet.sh`)에서 돌지 않습니다. 로컬 테스트는 `anchor build`(v0)로 다시 빌드하거나 Agave 4.x `solana-test-validator`를 씁니다. 4.4.2 검증기에서도 `tests/flow.ts` 전부 통과.

## 빌드 환경 메모 (Solana CLI 2.1 + Anchor 0.30.1)

- `Cargo.lock`이 Rust 1.79(빌드 도구 Cargo)에 맞게 고정돼 있습니다. `cargo update`를 하면 edition 2024 크레이트가 들어와 빌드가 깨집니다.
- IDL 생성은 호스트 nightly 툴체인과 `proc-macro2 = 1.0.94` 고정이 필요합니다 (이미 lock에 반영).
- IDL이 바뀌면 `target/idl/ddpass.json`을 web의 `src/lib/chain/idl/`로 복사합니다.
- `keys/`(역할 키), `test-ledger/`, `target/`은 git에 올리지 않습니다.

## English summary

Anchor 0.30.1 program for D&D Pass (20 instructions). On vessel arrival, `attest_arrival` + `pay_and_issue_do` pay the carrier and issue a non-transferable, single-use D/O PDA in one transaction. Two settlement modes: `RECORD` (a lender pays off-chain and signs) and `TRANSFER` (a protocol liquidity pool pays in a KRW stablecoin; funds and interest belong to LPs). No admin instruction can move funds. Deployed on devnet (built as SBPF v3 with Agave 4.x `cargo-build-sbf`; devnet rejects SBPF v0). Locally: clone next to the `web` repo, then `anchor build && ./scripts/localnet.sh && node tests/flow.ts`.
