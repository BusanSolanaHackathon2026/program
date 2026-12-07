import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { Connection, Keypair, LAMPORTS_PER_SOL } from "@solana/web3.js";
import { getAccount } from "@solana/spl-token";
import {
  DdPass,
  MODE,
  decodeInvoice,
  num,
} from "../../web/src/lib/chain/ddpass.ts";

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(here, "..");
const KEYS = process.env.KEYS_DIR ?? path.join(root, "keys");
const RPC = process.env.RPC_URL ?? "http://127.0.0.1:8899";
const idl = JSON.parse(
  fs.readFileSync(path.join(root, "target/idl/ddpass.json"), "utf8"),
);

function key(name: string): Keypair {
  const f = path.join(KEYS, `${name}.json`);
  if (!fs.existsSync(f)) {
    fs.mkdirSync(KEYS, { recursive: true });
    fs.writeFileSync(
      f,
      JSON.stringify(Array.from(Keypair.generate().secretKey)),
    );
  }
  return Keypair.fromSecretKey(
    Uint8Array.from(JSON.parse(fs.readFileSync(f, "utf8"))),
  );
}

let failed = 0;
function eq(label: string, got: unknown, want: unknown) {
  const ok = got === want;
  if (!ok) failed++;
  console.log(
    `${ok ? "  ✓" : "  ✗"} ${label}: ${got}${ok ? "" : ` (기대 ${want})`}`,
  );
}

const conn = new Connection(RPC, "confirmed");
const keys = {
  admin: key("admin"),
  lender: key("lender"),
  attester: key("attester"),
  oracle: key("oracle"),
  gate: key("gate"),
  fee: key("fee"),
  carriers: { haeun: key("carrier_haeun"), dongnam: key("carrier_dongnam") },
  shippers: { hanbit: key("shipper_hanbit") },
};
const dd = new DdPass(conn, idl, keys);

const TARIFF = [
  { code: "THC", amount: 380_000 },
  { code: "DOC", amount: 50_000 },
  { code: "WHF", amount: 16_000 },
  { code: "CCF", amount: 60_000 },
];

async function main() {
  console.log("RPC", RPC, "program", dd.programId.toBase58());
  const sig = await conn.requestAirdrop(
    keys.admin.publicKey,
    100 * LAMPORTS_PER_SOL,
  );
  await conn.confirmTransaction(sig, "confirmed");
  for (const k of [
    keys.lender,
    keys.attester,
    keys.oracle,
    keys.gate,
    keys.fee,
    ...Object.values(keys.carriers),
    ...Object.values(keys.shippers),
  ])
    await dd.fund(k.publicKey, 2);

  const mint = await dd.createKrwMint();
  const start =
    Math.floor(Date.parse("2026-11-26T00:00:00Z") / 1000) -
    (await dd.chainClock());
  await dd.initConfig(mint, {
    phase: 2,
    settleMode: MODE.RECORD,
    timeOffset: start,
  });
  await dd.registerCarrier("haeun", "해운라인", 3, 8_000);
  await dd.registerCarrier("dongnam", "동남해운", 3, 8_000);
  await dd.initShipper("hanbit", "214-86-37521");

  console.log("\n[11/26] 여신기관 한도 승인 · 규칙");
  await dd.attestCollateral("hanbit", 60_000_000, true, "2027-11-25T15:00:00Z");
  await dd.mintKrw(mint, keys.shippers.hanbit.publicKey, 80_000_000);
  await dd.lockStable("hanbit", mint, 50_000_000);
  await dd.setAutoRule("hanbit", {
    carriers: ["haeun", "dongnam"],
    items: ["THC", "DOC", "WHF", "CCF", "STG", "DET"],
    perInvoiceCap: 3_000_000,
    bufferBps: 12_000,
    overflow: "REQUEST",
  });
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  const A = dd.program.account as any;
  const sp = dd.shipperPda("hanbit");
  let s = await A.shipper.fetch(sp);
  eq("여신기관 승인 한도", num(s.securityValue), 60_000_000);
  eq("잠긴 원화 스테이블코인", num(s.stableLocked), 50_000_000);

  console.log("\n[11/28] 선사 시스템 자동 청구");
  await dd.setTime("2026-11-28T05:02:00Z");
  const BL = "HNLU2611E0042";
  await dd.issueInvoice("haeun", "hanbit", {
    bl: BL,
    vessel: "HAEUN PIONEER",
    etaIso: "2026-12-02T21:00:00Z",
    containers: 2,
    items: TARIFF,
  });
  const invPda = dd.invoicePda("haeun", BL);
  let inv = decodeInvoice(await A.invoice.fetch(invPda));
  eq("청구 상태", inv.status, "RESERVED");
  eq("예상 금액", inv.estimate, 506_000);
  eq("예약 (×120%)", inv.reserved, 607_200);

  console.log(
    "\n[12/03 06:12] 입항 → 지급 + D/O (RECORD: 여신기관 지급 확인 서명)",
  );
  await dd.setTime("2026-12-02T21:12:00Z");
  const paySig = await dd.arriveAndPay(
    "HAEUN PIONEER",
    [
      {
        pubkey: invPda,
        carrierAuthority: keys.carriers.haeun.publicKey,
        bl: BL,
      },
    ],
    MODE.RECORD,
    null,
  );
  console.log("  tx", paySig);
  inv = decodeInvoice(await A.invoice.fetch(invPda));
  eq("청구 상태", inv.status, "DO_ISSUED");
  eq("남은 예약", inv.reserved, 101_200);
  eq("만기", inv.dueAt, "2026-12-13T14:59:59.000Z");
  const d = await A.deliveryOrder.fetch(dd.doPda(invPda));
  eq(
    "D/O 번호",
    `DO-2612-${String(d.doNo + 42).padStart(5, "0")}`,
    "DO-2612-00042",
  );
  let c = await A.carrier.fetch(dd.carrierPda("haeun"));
  eq("선사 수령", num(c.received), 503_470);

  console.log("\n[12/09 09:40] 게이트 반출");
  await dd.setTime("2026-12-09T00:40:00Z");
  await dd.markReleased(invPda);
  let fail = "";
  try {
    await dd.markReleased(invPda);
  } catch (e) {
    fail =
      String(e).includes("AlreadyReleased") || String(e).includes("이미 반출")
        ? "거절됨"
        : String(e).slice(0, 80);
  }
  eq("같은 D/O 재사용", fail, "거절됨");

  console.log("\n[12/09 15:00] 선사 최종 확정 (보관료 3일 × 2대)");
  await dd.setTime("2026-12-09T06:00:00Z");
  await dd.finalizeInvoice(
    "haeun",
    invPda,
    sp,
    [{ code: "STG", amount: 48_000 }],
    mint,
  );
  inv = decodeInvoice(await A.invoice.fetch(invPda));
  c = await A.carrier.fetch(dd.carrierPda("haeun"));
  eq("청구 상태", inv.status, "SETTLED");
  eq("선사 수령 합계", num(c.received), 551_230);
  eq("수수료 합계", num(c.feesPaid), 2_770);
  s = await A.shipper.fetch(sp);
  eq("화주 예약 잔액", num(s.reserved), 0);
  eq("화주 대출 잔액", num(s.outstanding), 554_000);

  console.log("\n[12/13 10:00] 상환");
  await dd.setTime("2026-12-13T01:00:00Z");
  await dd.repay("hanbit", invPda, mint);
  inv = decodeInvoice(await A.invoice.fetch(invPda));
  eq("이자", inv.interest, 1_727);
  eq("상환액", inv.repaid, 555_727);
  s = await A.shipper.fetch(sp);
  eq("대출 잔액", num(s.outstanding), 0);

  console.log(
    "\n[3단계] 유동성 풀: 공급자 예치 → 풀에서 선사로 실제 이체 → 상환 이자는 공급자 몫",
  );
  await dd.setParams(
    3,
    MODE.TRANSFER,
    (await dd.config()).timeOffset.toNumber(),
  );
  await dd.depositLiquidity(mint, keys.lender, 10_000_000);
  let pool = await dd.pool();
  eq("공급자 지분", pool.lenderShares, 10_000_000);
  await dd.setTime("2026-12-14T01:00:00Z");
  const BL2 = "HNLU2612E0007";
  await dd.issueInvoice("haeun", "hanbit", {
    bl: BL2,
    vessel: "HAEUN STAR",
    etaIso: "2026-12-16T21:00:00Z",
    containers: 2,
    items: TARIFF,
  });
  const inv2 = dd.invoicePda("haeun", BL2);
  const carrierAta = await dd.ata(mint, keys.carriers.haeun.publicKey);
  const feeAta = await dd.ata(mint, keys.fee.publicKey);
  const before = Number((await getAccount(conn, carrierAta)).amount);
  await dd.setTime("2026-12-16T21:10:00Z");
  const sig2 = await dd.arriveAndPay(
    "HAEUN STAR",
    [
      {
        pubkey: inv2,
        carrierAuthority: keys.carriers.haeun.publicKey,
        bl: BL2,
      },
    ],
    MODE.TRANSFER,
    mint,
  );
  console.log("  tx", sig2);
  eq(
    "선사 토큰 계정 입금",
    Number((await getAccount(conn, carrierAta)).amount) - before,
    503_470,
  );
  eq("수수료 지갑", Number((await getAccount(conn, feeAta)).amount), 2_530);
  pool = await dd.pool();
  eq("풀 금고 잔액", pool.vault, 10_000_000 - 506_000);
  eq("풀이 빌려준 원금", pool.lent, 506_000);
  let w = "";
  try {
    await dd.withdrawLiquidity(mint, keys.lender, 10_000_000);
  } catch (e) {
    w =
      String(e).includes("PoolIlliquid") || String(e).includes("잔액 부족")
        ? "거절됨"
        : String(e).slice(0, 80);
  }
  eq("빌려준 돈이 안 돌아왔는데 전액 인출", w, "거절됨");
  await dd.markReleased(inv2);
  await dd.setTime("2026-12-18T01:00:00Z");
  await dd.finalizeInvoice("haeun", inv2, sp, [], mint);
  await dd.repay("hanbit", inv2, mint);
  const i2 = decodeInvoice(await A.invoice.fetch(inv2));
  pool = await dd.pool();
  eq("상환 (원금 + 이자)", i2.repaid, 506_000 + i2.interest);
  eq("풀 금고 = 원금 + 이자", pool.vault, 10_000_000 + i2.interest);
  eq("풀이 빌려준 원금", pool.lent, 0);
  const lpAta = await dd.ata(mint, keys.lender.publicKey);
  const lpBefore = Number((await getAccount(conn, lpAta)).amount);
  await dd.withdrawLiquidity(mint, keys.lender, pool.lenderShares);
  eq(
    "공급자 전액 인출 (이자 포함)",
    Number((await getAccount(conn, lpAta)).amount) - lpBefore,
    10_000_000 + i2.interest,
  );

  console.log(failed ? `\n실패 ${failed}건` : "\n모두 통과");
  process.exit(failed ? 1 : 0);
}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});
