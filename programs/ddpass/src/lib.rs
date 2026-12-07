//! D&D Pass 온체인 프로그램 (devnet)
//!
//! 계산 규칙은 web 저장소의 src/lib/domain/engine.ts(mock 엔진) 참고.
//!
//! - 0~2단계 (settle_mode = RECORD): 돈은 여신기관이 오프체인에서 집행,
//!   pay_and_issue_do로 여신기관 서명(지급 확인)을 받아 지급 기록 + D/O 발급을 한 번에 처리.
//! - 3단계 (settle_mode = TRANSFER): D&D Pass 프로토콜 유동성 풀 → 선사 토큰 이체, 수수료 → fee_wallet,
//!   D/O 발급을 한 instruction에서 진행. 원화 스테이블코인(데모용) 하나만 사용.
//!   공급자는 deposit_liquidity로 지분을 받고 withdraw_liquidity로 지분만큼 찾아감. 
//!   관리자 키로는 풀 자금을 옮길 수 없음.
//! - D/O는 프로그램 계정(PDA)으로 양도 불가, 상태 필드로 1회 사용.

use anchor_lang::prelude::*;
use anchor_spl::token::{self, Mint, Token, TokenAccount, Transfer};

declare_id!("DABmZLwFz58vxPSruSj1DDLjuMJzTPMbFCkWcgiD2bRC");

pub const DAY: i64 = 86_400;
pub const KST: i64 = 9 * 3_600;
pub const MAX_ITEMS: usize = 6;
pub const MAX_EXTRA: usize = 3;
pub const MAX_DRAWS: usize = 4;
pub const MAX_RULE_CARRIERS: usize = 4;

// 청구 항목 코드 (AutoRule.items 비트마스크의 비트 번호)
pub const THC: u8 = 0;
pub const DOC: u8 = 1;
pub const WHF: u8 = 2;
pub const CCF: u8 = 3;
pub const STG: u8 = 4;
pub const DET: u8 = 5;
pub const ETC: u8 = 6;

// Invoice.status
pub const PENDING: u8 = 0;
pub const RESERVED: u8 = 1;
pub const DO_ISSUED: u8 = 2;
pub const RELEASED: u8 = 3;
pub const SETTLED: u8 = 4;
pub const REPAID: u8 = 5;
pub const OVERDUE: u8 = 6;
pub const REJECTED: u8 = 7;

// Invoice.kind
pub const MAIN: u8 = 0;
pub const ADJ: u8 = 1;

// Config.settle_mode
pub const RECORD: u8 = 0;
pub const TRANSFER: u8 = 1;

#[program]
pub mod ddpass {
    use super::*;

    // ── 설정 ────────────────────────────────────────────────

    pub fn init_config(ctx: Context<InitConfig>, p: ConfigParams) -> Result<()> {
        let c = &mut ctx.accounts.config;
        c.admin = ctx.accounts.admin.key();
        c.lender = p.lender;
        c.attester = p.attester;
        c.oracle = p.oracle;
        c.gate = p.gate;
        c.fee_wallet = p.fee_wallet;
        c.krw_mint = ctx.accounts.krw_mint.key();
        c.phase = p.phase;
        c.settle_mode = p.settle_mode;
        c.ltv_stable_bps = p.ltv_stable_bps;
        c.ltv_security_bps = p.ltv_security_bps;
        c.fee_bps = p.fee_bps;
        c.buffer_bps = p.buffer_bps;
        c.apr_bps = p.apr_bps;
        c.term_days = p.term_days;
        c.time_offset = p.time_offset;
        c.do_seq = 0;
        c.bump = ctx.bumps.config;
        Ok(())
    }

    /// 단계·정산 모드·데모 시계 (관리자).
    pub fn set_params(ctx: Context<AdminOnly>, phase: u8, settle_mode: u8, time_offset: i64) -> Result<()> {
        require!(phase <= 3 && settle_mode <= TRANSFER, DdError::BadParam);
        let c = &mut ctx.accounts.config;
        c.phase = phase;
        c.settle_mode = settle_mode;
        c.time_offset = time_offset;
        Ok(())
    }

    pub fn register_carrier(ctx: Context<RegisterCarrier>, name: String, free_days: u8, stg_per_day: u64) -> Result<()> {
        require!(name.len() <= 32, DdError::BadParam);
        let c = &mut ctx.accounts.carrier;
        c.authority = ctx.accounts.carrier_authority.key();
        c.name = name;
        c.free_days = free_days;
        c.stg_per_day = stg_per_day;
        c.bump = ctx.bumps.carrier;
        Ok(())
    }

    pub fn init_shipper(ctx: Context<InitShipper>, biz_hash: [u8; 32]) -> Result<()> {
        let s = &mut ctx.accounts.shipper;
        s.authority = ctx.accounts.authority.key();
        s.biz_hash = biz_hash;
        s.bump = ctx.bumps.shipper;
        Ok(())
    }

    // ── 담보 ────────────────────────────────────────────────

    /// 여신기관이 승인 한도·유효 여부를 서명해 올림 (value = 승인 한도, pledged = 한도 유효. 인정비율은 Config, 기본 100%).
    pub fn attest_collateral(ctx: Context<AttestCollateral>, value: u64, pledged: bool, expires_at: i64, ref_hash: [u8; 32]) -> Result<()> {
        let cfg = &ctx.accounts.config;
        let now = now(cfg)?;
        let a = &mut ctx.accounts.attestation;
        a.shipper = ctx.accounts.shipper.key();
        a.attester = ctx.accounts.attester.key();
        a.value = value;
        a.pledged = pledged;
        a.expires_at = expires_at;
        a.ref_hash = ref_hash;
        a.bump = ctx.bumps.attestation;
        let s = &mut ctx.accounts.shipper;
        let before = limit(cfg, s);
        s.security_value = if pledged && expires_at > now { bps(value, cfg.ltv_security_bps) } else { 0 };
        msg!("attest_collateral value={} pledged={} limit {} -> {}", value, pledged, before, limit(cfg, s));
        Ok(())
    }

    /// 2단계: 원화 스테이블코인을 프로그램 금고에 잠금. 금고 권한은 Config PDA뿐.
    pub fn lock_stable(ctx: Context<LockStable>, amount: u64) -> Result<()> {
        require!(ctx.accounts.config.phase >= 2, DdError::PhaseNotEnabled);
        require!(amount > 0, DdError::BadParam);
        token::transfer(
            CpiContext::new(
                ctx.accounts.token_program.to_account_info(),
                Transfer {
                    from: ctx.accounts.shipper_ata.to_account_info(),
                    to: ctx.accounts.lock_vault.to_account_info(),
                    authority: ctx.accounts.authority.to_account_info(),
                },
            ),
            amount,
        )?;
        let s = &mut ctx.accounts.shipper;
        s.stable_locked = s.stable_locked.checked_add(amount).ok_or(DdError::Overflow)?;
        msg!("lock_stable {} limit={}", amount, limit(&ctx.accounts.config, s));
        Ok(())
    }

    pub fn unlock_stable(ctx: Context<UnlockStable>, amount: u64) -> Result<()> {
        let cfg = &ctx.accounts.config;
        let s = &ctx.accounts.shipper;
        require!(amount > 0 && amount <= s.stable_locked, DdError::BadParam);
        require!(s.overdue == 0, DdError::Overdue);
        let new_limit = limit(cfg, s) - bps(amount, cfg.ltv_stable_bps) as i128;
        require!(new_limit >= (s.reserved + s.outstanding) as i128, DdError::LimitTooLow);
        let seeds: &[&[u8]] = &[b"config", &[cfg.bump]];
        token::transfer(
            CpiContext::new_with_signer(
                ctx.accounts.token_program.to_account_info(),
                Transfer {
                    from: ctx.accounts.lock_vault.to_account_info(),
                    to: ctx.accounts.shipper_ata.to_account_info(),
                    authority: ctx.accounts.config.to_account_info(),
                },
                &[seeds],
            ),
            amount,
        )?;
        ctx.accounts.shipper.stable_locked -= amount;
        Ok(())
    }

    // ── 청구·승인 ───────────────────────────────────────────

    pub fn set_auto_rule(ctx: Context<ShipperOnly>, rule: AutoRuleArgs) -> Result<()> {
        require!(rule.carriers.len() <= MAX_RULE_CARRIERS, DdError::BadParam);
        let s = &mut ctx.accounts.shipper;
        s.rule_set = true;
        s.rule_carriers = [Pubkey::default(); MAX_RULE_CARRIERS];
        for (i, k) in rule.carriers.iter().enumerate() {
            s.rule_carriers[i] = *k;
        }
        s.rule_n = rule.carriers.len() as u8;
        s.rule_items = rule.items;
        s.rule_cap = rule.per_invoice_cap;
        s.rule_buffer_bps = rule.buffer_bps;
        s.rule_reject = rule.reject_overflow;
        Ok(())
    }

    /// 입항 N일 전 선사 시스템 키가 서명 (적하목록 + 요율표로 계산한 항목).
    pub fn issue_invoice(ctx: Context<IssueInvoice>, a: IssueArgs) -> Result<()> {
        require!(!a.items.is_empty() && a.items.len() <= MAX_ITEMS, DdError::BadParam);
        let cfg = &ctx.accounts.config;
        let now = now(cfg)?;
        let total: u64 = a.items.iter().map(|x| x.amount).sum();
        require!(total > 0, DdError::BadParam);
        let carrier_key = ctx.accounts.carrier.key();
        let shipper_key = ctx.accounts.shipper.key();
        let s = &mut ctx.accounts.shipper;
        let buffer = if s.rule_set { s.rule_buffer_bps } else { cfg.buffer_bps };
        let check = rule_check(cfg, s, &carrier_key, &a.items, buffer);

        let inv = &mut ctx.accounts.invoice;
        inv.shipper = shipper_key;
        inv.carrier = carrier_key;
        inv.bl = a.bl;
        inv.vessel = a.vessel;
        inv.kind = MAIN;
        inv.seq = 0;
        inv.parent = Pubkey::default();
        inv.containers = a.containers;
        inv.eta = a.eta;
        inv.issued_at = now;
        inv.buffer_bps = buffer;
        inv.estimate = total;
        inv.n_items = a.items.len() as u8;
        for (i, it) in a.items.iter().enumerate() {
            inv.items[i] = *it;
        }
        inv.bump = ctx.bumps.invoice;
        match check {
            Ok(()) => {
                inv.status = RESERVED;
                inv.auto_approved = true;
                inv.reserved = bps(total, buffer);
                s.reserved += inv.reserved;
                msg!("issue_invoice auto-approved reserve={}", inv.reserved);
            }
            Err(e) => {
                inv.status = if s.rule_set && s.rule_reject && e != DdError::LimitTooLow { REJECTED } else { PENDING };
                msg!("issue_invoice rule failed: {:?} -> status {}", e, inv.status);
            }
        }
        Ok(())
    }

    pub fn approve_invoice(ctx: Context<ShipperInvoice>) -> Result<()> {
        let cfg = &ctx.accounts.config;
        let now = now(cfg)?;
        let s = &mut ctx.accounts.shipper;
        let inv = &mut ctx.accounts.invoice;
        require!(inv.status == PENDING, DdError::BadStatus);
        if inv.kind == ADJ {
            require!(inv.estimate as i128 <= available(cfg, s), DdError::LimitTooLow);
            pay_adjustment(cfg, s, &mut ctx.accounts.carrier, inv, now)?;
            // TRANSFER 모드의 추가 청구 이체는 add_charge 경로와 같이 데모에서는 RECORD로만 다룬다
            return Ok(());
        }
        let need = bps(inv.estimate, inv.buffer_bps);
        require!(need as i128 <= available(cfg, s), DdError::LimitTooLow);
        inv.status = RESERVED;
        inv.reserved = need;
        s.reserved += need;
        Ok(())
    }

    pub fn reject_invoice(ctx: Context<ShipperInvoice>) -> Result<()> {
        let inv = &mut ctx.accounts.invoice;
        require!(inv.status == PENDING, DdError::BadStatus);
        inv.status = REJECTED;
        Ok(())
    }

    // ── 입항 · 지급 + D/O ───────────────────────────────────

    /// 입항 오라클이 본선 입항 사실만 서명 (PORT-MIS 조회 결과).
    pub fn attest_arrival(ctx: Context<AttestArrival>, vessel: [u8; 16]) -> Result<()> {
        let now = now(&ctx.accounts.config)?;
        let a = &mut ctx.accounts.arrival;
        a.vessel = vessel;
        a.arrived_at = now;
        a.bump = ctx.bumps.arrival;
        Ok(())
    }

    /// 원자적: 지급(기록 또는 이체) + 수수료 + 대출 생성 + D/O 발급.
    /// RECORD 모드는 여신기관 서명이 지급 확인. TRANSFER 모드는 금고에서 실제로 이체.
    pub fn pay_and_issue_do(ctx: Context<PayAndIssueDo>, pay_ref: [u8; 32], pdf_hash: [u8; 32]) -> Result<()> {
        let mode = ctx.accounts.config.settle_mode;
        let exec = ctx.accounts.executor.key();
        if mode == RECORD {
            require_keys_eq!(exec, ctx.accounts.config.lender, DdError::Unauthorized);
        } else {
            require!(exec == ctx.accounts.config.lender || exec == ctx.accounts.config.oracle, DdError::Unauthorized);
        }
        let now = now(&ctx.accounts.config)?;
        let inv = &mut ctx.accounts.invoice;
        require!(inv.kind == MAIN && inv.status == RESERVED, DdError::BadStatus);
        require!(inv.vessel == ctx.accounts.arrival.vessel, DdError::BadParam);

        let amount = inv.estimate;
        let fee = bps(amount, ctx.accounts.config.fee_bps);
        let pooled = mode == TRANSFER;
        if pooled {
            pay_from_vault(
                &ctx.accounts.config,
                ctx.accounts.token_program.as_ref(),
                ctx.accounts.pool_vault.as_deref(),
                ctx.accounts.carrier_ata.as_deref(),
                ctx.accounts.fee_ata.as_deref(),
                &ctx.accounts.carrier,
                amount,
                fee,
            )?;
        }
        let s = &mut ctx.accounts.shipper;
        inv.reserved = inv.reserved.saturating_sub(amount);
        s.reserved = s.reserved.saturating_sub(amount);
        s.outstanding += amount;
        push_draw(inv, amount, now)?;
        inv.fee_total += fee;
        inv.arrived_at = now;
        inv.due_at = due_from(now, ctx.accounts.config.term_days);
        inv.pay_ref = pay_ref;
        inv.pooled = pooled;
        inv.status = DO_ISSUED;
        let c = &mut ctx.accounts.carrier;
        c.received += amount - fee;
        c.fees_paid += fee;

        let cfg = &mut ctx.accounts.config;
        let d = &mut ctx.accounts.delivery_order;
        d.invoice = inv.key();
        d.holder = s.authority;
        d.carrier = c.key();
        d.do_no = cfg.do_seq;
        d.issued_at = now;
        d.status = 0;
        d.pdf_hash = pdf_hash;
        d.bump = ctx.bumps.delivery_order;
        cfg.do_seq += 1;
        if pooled {
            cfg.pool_lent += amount;
        }
        msg!("pay_and_issue_do mode={} amount={} fee={} do_no={}", mode, amount, fee, d.do_no);
        Ok(())
    }

    /// 게이트: D/O 1회 사용 처리 (반출).
    pub fn mark_released(ctx: Context<MarkReleased>) -> Result<()> {
        let now = now(&ctx.accounts.config)?;
        let d = &mut ctx.accounts.delivery_order;
        require!(d.status == 0, DdError::AlreadyReleased);
        d.status = 1;
        d.released_at = now;
        let inv = &mut ctx.accounts.invoice;
        inv.released_at = now;
        if inv.status == DO_ISSUED {
            inv.status = RELEASED;
        }
        Ok(())
    }

    // ── 정산 · 상환 ─────────────────────────────────────────

    /// 선사가 반출 뒤 최종 금액 확정 (보관료 등 추가 항목). 남은 예약은 해제.
    pub fn finalize_invoice(ctx: Context<CarrierInvoice>, extra: Vec<ChargeItem>) -> Result<()> {
        require!(extra.len() <= MAX_EXTRA, DdError::BadParam);
        let cfg = &ctx.accounts.config;
        let now = now(cfg)?;
        let s = &mut ctx.accounts.shipper;
        let inv = &mut ctx.accounts.invoice;
        require!(inv.status == RELEASED, DdError::BadStatus);
        let total: u64 = extra.iter().map(|x| x.amount).sum();
        require!(total as i128 <= inv.reserved as i128 + available(cfg, s), DdError::LimitTooLow);
        if total > 0 {
            let fee = bps(total, cfg.fee_bps);
            if inv.pooled {
                pay_from_vault(
                    cfg,
                    ctx.accounts.token_program.as_ref(),
                    ctx.accounts.pool_vault.as_deref(),
                    ctx.accounts.carrier_ata.as_deref(),
                    ctx.accounts.fee_ata.as_deref(),
                    &ctx.accounts.carrier,
                    total,
                    fee,
                )?;
            }
            for (i, it) in extra.iter().enumerate() {
                inv.extra[i] = *it;
            }
            inv.n_extra = extra.len() as u8;
            push_draw(inv, total, now)?;
            inv.fee_total += fee;
            s.outstanding += total;
            let c = &mut ctx.accounts.carrier;
            c.received += total - fee;
            c.fees_paid += fee;
        }
        s.reserved = s.reserved.saturating_sub(inv.reserved);
        inv.released_reserve = inv.reserved.saturating_sub(total);
        inv.reserved = 0;
        inv.status = SETTLED;
        inv.settled_at = now;
        if inv.pooled {
            ctx.accounts.config.pool_lent += total;
        }
        Ok(())
    }

    /// 반출 뒤 추가 청구 (반납 지연료 등). 규칙 통과 시 즉시 지급, 아니면 화주 승인 대기.
    pub fn add_charge(ctx: Context<AddCharge>, seq: u8, items: Vec<ChargeItem>, reason_hash: [u8; 32]) -> Result<()> {
        require!(!items.is_empty() && items.len() <= MAX_ITEMS, DdError::BadParam);
        let cfg = &ctx.accounts.config;
        let now = now(cfg)?;
        let parent = &ctx.accounts.parent;
        require!(parent.kind == MAIN && parent.released_at > 0, DdError::BadStatus);
        let total: u64 = items.iter().map(|x| x.amount).sum();
        require!(total > 0, DdError::BadParam);
        let carrier_key = ctx.accounts.carrier.key();
        let s = &mut ctx.accounts.shipper;
        let inv = &mut ctx.accounts.invoice;
        inv.shipper = parent.shipper;
        inv.carrier = parent.carrier;
        inv.bl = parent.bl;
        inv.vessel = parent.vessel;
        inv.kind = ADJ;
        inv.seq = seq;
        inv.parent = parent.key();
        inv.containers = parent.containers;
        inv.issued_at = now;
        inv.estimate = total;
        inv.n_items = items.len() as u8;
        for (i, it) in items.iter().enumerate() {
            inv.items[i] = *it;
        }
        inv.pay_ref = reason_hash;
        inv.bump = ctx.bumps.invoice;
        // 추가 청구는 예약 없이 바로 지급하므로 여유분 대신 금액 그대로 한도를 본다
        let check = rule_check(cfg, s, &carrier_key, &items, 10_000);
        if check.is_ok() {
            inv.auto_approved = true;
            pay_adjustment(cfg, s, &mut ctx.accounts.carrier, inv, now)?;
        } else {
            inv.status = PENDING;
        }
        Ok(())
    }

    pub fn repay(ctx: Context<Repay>) -> Result<()> {
        let cfg = &ctx.accounts.config;
        let now = now(cfg)?;
        let inv = &mut ctx.accounts.invoice;
        require!(inv.status == SETTLED || inv.status == OVERDUE, DdError::BadStatus);
        let p = principal(inv);
        let interest = interest_at(inv, cfg.apr_bps, now);
        if inv.pooled {
            let (Some(tp), Some(from), Some(to)) = (
                ctx.accounts.token_program.as_ref(),
                ctx.accounts.shipper_ata.as_ref(),
                ctx.accounts.pool_vault.as_deref(),
            ) else {
                return err!(DdError::MissingAccounts);
            };
            token::transfer(
                CpiContext::new(
                    tp.to_account_info(),
                    Transfer { from: from.to_account_info(), to: to.to_account_info(), authority: ctx.accounts.authority.to_account_info() },
                ),
                p + interest,
            )?;
        }
        let s = &mut ctx.accounts.shipper;
        if inv.status == OVERDUE {
            s.overdue = s.overdue.saturating_sub(1);
        }
        s.outstanding = s.outstanding.saturating_sub(p);
        inv.repaid = p + interest;
        inv.interest = interest;
        inv.repaid_at = now;
        inv.status = REPAID;
        if inv.pooled {
            let c = &mut ctx.accounts.config;
            c.pool_lent = c.pool_lent.saturating_sub(p);
        }
        msg!("repay principal={} interest={} total={}", p, interest, p + interest);
        Ok(())
    }

    // ── 3단계 유동성 풀 (A-2: 프로토콜은 우리, 자금은 공급자) ──

    /// 유동성 공급: 공급자 토큰 → 풀 금고, 풀 가치 대비 지분 발행.
    pub fn deposit_liquidity(ctx: Context<Liquidity>, amount: u64) -> Result<()> {
        require!(amount > 0, DdError::BadParam);
        let value = ctx.accounts.pool_vault.amount as u128 + ctx.accounts.config.pool_lent as u128;
        let total = ctx.accounts.config.pool_shares as u128;
        let shares = if total == 0 || value == 0 { amount as u128 } else { amount as u128 * total / value } as u64;
        require!(shares > 0, DdError::BadParam);
        token::transfer(
            CpiContext::new(
                ctx.accounts.token_program.to_account_info(),
                Transfer {
                    from: ctx.accounts.provider_ata.to_account_info(),
                    to: ctx.accounts.pool_vault.to_account_info(),
                    authority: ctx.accounts.provider.to_account_info(),
                },
            ),
            amount,
        )?;
        let lp = &mut ctx.accounts.position;
        lp.provider = ctx.accounts.provider.key();
        lp.shares += shares;
        lp.deposited += amount;
        lp.bump = ctx.bumps.position;
        ctx.accounts.config.pool_shares += shares;
        msg!("deposit_liquidity amount={} shares={}", amount, shares);
        Ok(())
    }

    /// 유동성 회수. 빌려준 돈이 돌아오기 전에는 금고 잔액까지만.
    pub fn withdraw_liquidity(ctx: Context<Liquidity>, shares: u64) -> Result<()> {
        let lp = &ctx.accounts.position;
        require!(shares > 0 && shares <= lp.shares, DdError::BadParam);
        let cfg = &ctx.accounts.config;
        let value = ctx.accounts.pool_vault.amount as u128 + cfg.pool_lent as u128;
        let amount = (shares as u128 * value / cfg.pool_shares as u128) as u64;
        require!(amount <= ctx.accounts.pool_vault.amount, DdError::PoolIlliquid);
        let seeds: &[&[u8]] = &[b"config", &[cfg.bump]];
        token::transfer(
            CpiContext::new_with_signer(
                ctx.accounts.token_program.to_account_info(),
                Transfer {
                    from: ctx.accounts.pool_vault.to_account_info(),
                    to: ctx.accounts.provider_ata.to_account_info(),
                    authority: ctx.accounts.config.to_account_info(),
                },
                &[seeds],
            ),
            amount,
        )?;
        let lp = &mut ctx.accounts.position;
        lp.shares -= shares;
        lp.withdrawn += amount;
        ctx.accounts.config.pool_shares -= shares;
        msg!("withdraw_liquidity shares={} amount={}", shares, amount);
        Ok(())
    }

    /// 누구나 호출 (크랭크): 만기 경과 → 연체. 연체 중에는 자동 승인과 해제가 멈춤.
    pub fn mark_overdue(ctx: Context<MarkOverdue>) -> Result<()> {
        let now = now(&ctx.accounts.config)?;
        let inv = &mut ctx.accounts.invoice;
        require!(matches!(inv.status, DO_ISSUED | RELEASED | SETTLED), DdError::BadStatus);
        require!(inv.due_at > 0 && now > inv.due_at, DdError::NotDue);
        inv.status = OVERDUE;
        ctx.accounts.shipper.overdue += 1;
        Ok(())
    }
}

// ── 계산 ─────────────────────────────

pub fn bps(v: u64, b: u16) -> u64 {
    ((v as u128 * b as u128) / 10_000) as u64
}

fn now(cfg: &Config) -> Result<i64> {
    Ok(Clock::get()?.unix_timestamp + cfg.time_offset)
}

fn kst_day(t: i64) -> i64 {
    (t + KST).div_euclid(DAY)
}

pub fn kst_days(from: i64, to: i64) -> i64 {
    (kst_day(to) - kst_day(from)).max(0)
}

/// 만기 = 지급일(KST) + term_days 의 23:59:59 KST
pub fn due_from(at: i64, term_days: u16) -> i64 {
    kst_day(at) * DAY - KST + (term_days as i64 + 1) * DAY - 1
}

pub fn limit(cfg: &Config, s: &Shipper) -> i128 {
    s.security_value as i128 + bps(s.stable_locked, cfg.ltv_stable_bps) as i128
}

pub fn available(cfg: &Config, s: &Shipper) -> i128 {
    limit(cfg, s) - s.reserved as i128 - s.outstanding as i128
}

fn principal(inv: &Invoice) -> u64 {
    inv.draws[..inv.n_draws as usize].iter().map(|d| d.amount).sum()
}

/// draw별 일할 이자 합산 후 반올림
pub fn interest_at(inv: &Invoice, apr_bps: u16, at: i64) -> u64 {
    let num: u128 = inv.draws[..inv.n_draws as usize]
        .iter()
        .map(|d| d.amount as u128 * apr_bps as u128 * kst_days(d.at, at) as u128)
        .sum();
    let den: u128 = 10_000 * 365;
    ((num + den / 2) / den) as u64
}

fn push_draw(inv: &mut Invoice, amount: u64, at: i64) -> Result<()> {
    let n = inv.n_draws as usize;
    require!(n < MAX_DRAWS, DdError::TooManyDraws);
    inv.draws[n] = Draw { amount, at };
    inv.n_draws += 1;
    Ok(())
}

fn rule_check(cfg: &Config, s: &Shipper, carrier: &Pubkey, items: &[ChargeItem], buffer_bps: u16) -> std::result::Result<(), DdError> {
    if s.overdue > 0 {
        return Err(DdError::Overdue);
    }
    if !s.rule_set {
        return Err(DdError::NoRule);
    }
    if !s.rule_carriers[..s.rule_n as usize].contains(carrier) {
        return Err(DdError::CarrierNotAllowed);
    }
    if items.iter().any(|it| s.rule_items & (1u8 << it.code) == 0) {
        return Err(DdError::ItemNotAllowed);
    }
    let total: u64 = items.iter().map(|x| x.amount).sum();
    if total > s.rule_cap {
        return Err(DdError::OverCap);
    }
    if bps(total, buffer_bps) as i128 > available(cfg, s) {
        return Err(DdError::LimitTooLow);
    }
    Ok(())
}

fn pay_adjustment(cfg: &Config, s: &mut Shipper, c: &mut Carrier, inv: &mut Invoice, now: i64) -> Result<()> {
    let amount = inv.estimate;
    let fee = bps(amount, cfg.fee_bps);
    push_draw(inv, amount, now)?;
    inv.fee_total = fee;
    inv.status = SETTLED;
    inv.settled_at = now;
    inv.due_at = due_from(now, cfg.term_days);
    s.outstanding += amount;
    c.received += amount - fee;
    c.fees_paid += fee;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn pay_from_vault<'info>(
    cfg: &Account<'info, Config>,
    token_program: Option<&Program<'info, Token>>,
    vault: Option<&Account<'info, TokenAccount>>,
    carrier_ata: Option<&Account<'info, TokenAccount>>,
    fee_ata: Option<&Account<'info, TokenAccount>>,
    carrier: &Account<'info, Carrier>,
    amount: u64,
    fee: u64,
) -> Result<()> {
    let (Some(tp), Some(vault), Some(to), Some(fee_to)) = (token_program, vault, carrier_ata, fee_ata) else {
        return err!(DdError::MissingAccounts);
    };
    require_keys_eq!(to.owner, carrier.authority, DdError::Unauthorized);
    require_keys_eq!(fee_to.owner, cfg.fee_wallet, DdError::Unauthorized);
    let seeds: &[&[u8]] = &[b"config", &[cfg.bump]];
    let signer = &[seeds];
    token::transfer(
        CpiContext::new_with_signer(
            tp.to_account_info(),
            Transfer { from: vault.to_account_info(), to: to.to_account_info(), authority: cfg.to_account_info() },
            signer,
        ),
        amount - fee,
    )?;
    if fee > 0 {
        token::transfer(
            CpiContext::new_with_signer(
                tp.to_account_info(),
                Transfer { from: vault.to_account_info(), to: fee_to.to_account_info(), authority: cfg.to_account_info() },
                signer,
            ),
            fee,
        )?;
    }
    Ok(())
}

// ── 계정 ────────────────────────────────────────────────────

#[account]
#[derive(InitSpace)]
pub struct Config {
    pub admin: Pubkey,
    pub lender: Pubkey,
    pub attester: Pubkey,
    pub oracle: Pubkey,
    pub gate: Pubkey,
    pub fee_wallet: Pubkey,
    pub krw_mint: Pubkey,
    pub phase: u8,
    pub settle_mode: u8,
    pub ltv_stable_bps: u16,
    pub ltv_security_bps: u16,
    pub fee_bps: u16,
    pub buffer_bps: u16,
    pub apr_bps: u16,
    pub term_days: u16,
    pub time_offset: i64,
    pub do_seq: u32,
    /// 유동성 풀 지분 총량
    pub pool_shares: u64,
    /// 풀이 빌려주고 아직 돌려받지 못한 원금 (풀 가치 = 금고 잔액 + 이 값)
    pub pool_lent: u64,
    pub bump: u8,
}

#[account]
#[derive(InitSpace)]
pub struct LpPosition {
    pub provider: Pubkey,
    pub shares: u64,
    pub deposited: u64,
    pub withdrawn: u64,
    pub bump: u8,
}

#[account]
#[derive(InitSpace)]
pub struct Carrier {
    pub authority: Pubkey,
    #[max_len(32)]
    pub name: String,
    pub free_days: u8,
    pub stg_per_day: u64,
    pub received: u64,
    pub fees_paid: u64,
    pub bump: u8,
}

#[account]
#[derive(InitSpace)]
pub struct Shipper {
    pub authority: Pubkey,
    pub biz_hash: [u8; 32],
    /// 여신기관 승인 한도 × 인정비율 (승인 서명 때 계산, 기본 100%)
    pub security_value: u64,
    pub stable_locked: u64,
    pub reserved: u64,
    pub outstanding: u64,
    pub overdue: u16,
    pub rule_set: bool,
    pub rule_carriers: [Pubkey; MAX_RULE_CARRIERS],
    pub rule_n: u8,
    pub rule_items: u8,
    pub rule_cap: u64,
    pub rule_buffer_bps: u16,
    pub rule_reject: bool,
    pub bump: u8,
}

#[account]
#[derive(InitSpace)]
pub struct Attestation {
    pub shipper: Pubkey,
    pub attester: Pubkey,
    pub value: u64,
    pub pledged: bool,
    pub expires_at: i64,
    pub ref_hash: [u8; 32],
    pub bump: u8,
}

#[account]
#[derive(InitSpace)]
pub struct Invoice {
    pub shipper: Pubkey,
    pub carrier: Pubkey,
    pub parent: Pubkey,
    pub bl: [u8; 16],
    pub vessel: [u8; 16],
    pub kind: u8,
    pub seq: u8,
    pub status: u8,
    pub auto_approved: bool,
    pub containers: u8,
    pub items: [ChargeItem; MAX_ITEMS],
    pub n_items: u8,
    pub extra: [ChargeItem; MAX_EXTRA],
    pub n_extra: u8,
    pub estimate: u64,
    pub reserved: u64,
    pub released_reserve: u64,
    pub buffer_bps: u16,
    pub eta: i64,
    pub issued_at: i64,
    pub arrived_at: i64,
    pub released_at: i64,
    pub settled_at: i64,
    pub due_at: i64,
    pub repaid_at: i64,
    pub draws: [Draw; MAX_DRAWS],
    pub n_draws: u8,
    pub fee_total: u64,
    pub repaid: u64,
    pub interest: u64,
    /// RECORD: 여신기관 지급 참조번호 해시 · ADJ: 사유 해시
    pub pay_ref: [u8; 32],
    /// 3단계: 유동성 풀 자금으로 지급됨 (확정·상환도 풀로 정산)
    pub pooled: bool,
    pub bump: u8,
}

#[account]
#[derive(InitSpace)]
pub struct VesselArrival {
    pub vessel: [u8; 16],
    pub arrived_at: i64,
    pub bump: u8,
}

#[account]
#[derive(InitSpace)]
pub struct DeliveryOrder {
    pub invoice: Pubkey,
    pub holder: Pubkey,
    pub carrier: Pubkey,
    pub do_no: u32,
    pub issued_at: i64,
    pub released_at: i64,
    /// 0 = ISSUED, 1 = RELEASED
    pub status: u8,
    pub pdf_hash: [u8; 32],
    pub bump: u8,
}

#[derive(AnchorSerialize, AnchorDeserialize, Clone, Copy, Default, InitSpace, Debug)]
pub struct ChargeItem {
    pub code: u8,
    pub amount: u64,
}

#[derive(AnchorSerialize, AnchorDeserialize, Clone, Copy, Default, InitSpace, Debug)]
pub struct Draw {
    pub amount: u64,
    pub at: i64,
}

#[derive(AnchorSerialize, AnchorDeserialize, Clone)]
pub struct ConfigParams {
    pub lender: Pubkey,
    pub attester: Pubkey,
    pub oracle: Pubkey,
    pub gate: Pubkey,
    pub fee_wallet: Pubkey,
    pub phase: u8,
    pub settle_mode: u8,
    pub ltv_stable_bps: u16,
    pub ltv_security_bps: u16,
    pub fee_bps: u16,
    pub buffer_bps: u16,
    pub apr_bps: u16,
    pub term_days: u16,
    pub time_offset: i64,
}

#[derive(AnchorSerialize, AnchorDeserialize, Clone)]
pub struct AutoRuleArgs {
    pub carriers: Vec<Pubkey>,
    pub items: u8,
    pub per_invoice_cap: u64,
    pub buffer_bps: u16,
    pub reject_overflow: bool,
}

#[derive(AnchorSerialize, AnchorDeserialize, Clone)]
pub struct IssueArgs {
    pub bl: [u8; 16],
    pub vessel: [u8; 16],
    pub eta: i64,
    pub containers: u8,
    pub items: Vec<ChargeItem>,
}

// ── instruction 계정 ────────────────────────────────────────

#[derive(Accounts)]
pub struct InitConfig<'info> {
    #[account(mut)]
    pub admin: Signer<'info>,
    #[account(init, payer = admin, space = 8 + Config::INIT_SPACE, seeds = [b"config"], bump)]
    pub config: Account<'info, Config>,
    pub krw_mint: Account<'info, Mint>,
    /// 유동성 풀 금고 (3단계). 권한 = Config PDA, 자금은 공급자 지분
    #[account(init, payer = admin, seeds = [b"pool_vault"], bump, token::mint = krw_mint, token::authority = config)]
    pub pool_vault: Account<'info, TokenAccount>,
    pub token_program: Program<'info, Token>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct AdminOnly<'info> {
    pub admin: Signer<'info>,
    #[account(mut, seeds = [b"config"], bump = config.bump, has_one = admin @ DdError::Unauthorized)]
    pub config: Account<'info, Config>,
}

#[derive(Accounts)]
pub struct RegisterCarrier<'info> {
    #[account(mut)]
    pub admin: Signer<'info>,
    #[account(seeds = [b"config"], bump = config.bump, has_one = admin @ DdError::Unauthorized)]
    pub config: Account<'info, Config>,
    /// CHECK: 선사(선사 시스템) 지갑 주소.
    pub carrier_authority: UncheckedAccount<'info>,
    #[account(init, payer = admin, space = 8 + Carrier::INIT_SPACE, seeds = [b"carrier", carrier_authority.key().as_ref()], bump)]
    pub carrier: Account<'info, Carrier>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct InitShipper<'info> {
    #[account(mut)]
    pub payer: Signer<'info>,
    pub authority: Signer<'info>,
    #[account(init, payer = payer, space = 8 + Shipper::INIT_SPACE, seeds = [b"shipper", authority.key().as_ref()], bump)]
    pub shipper: Account<'info, Shipper>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct AttestCollateral<'info> {
    #[account(mut, constraint = attester.key() == config.attester @ DdError::Unauthorized)]
    pub attester: Signer<'info>,
    #[account(seeds = [b"config"], bump = config.bump)]
    pub config: Account<'info, Config>,
    #[account(mut)]
    pub shipper: Account<'info, Shipper>,
    #[account(init_if_needed, payer = attester, space = 8 + Attestation::INIT_SPACE,
        seeds = [b"att", shipper.key().as_ref(), attester.key().as_ref()], bump)]
    pub attestation: Account<'info, Attestation>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct LockStable<'info> {
    #[account(mut)]
    pub authority: Signer<'info>,
    #[account(seeds = [b"config"], bump = config.bump)]
    pub config: Account<'info, Config>,
    #[account(mut, seeds = [b"shipper", authority.key().as_ref()], bump = shipper.bump)]
    pub shipper: Account<'info, Shipper>,
    #[account(address = config.krw_mint)]
    pub krw_mint: Account<'info, Mint>,
    #[account(mut, token::mint = krw_mint, token::authority = authority)]
    pub shipper_ata: Account<'info, TokenAccount>,
    #[account(init_if_needed, payer = authority, seeds = [b"lock", shipper.key().as_ref()], bump,
        token::mint = krw_mint, token::authority = config)]
    pub lock_vault: Account<'info, TokenAccount>,
    pub token_program: Program<'info, Token>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct UnlockStable<'info> {
    pub authority: Signer<'info>,
    #[account(seeds = [b"config"], bump = config.bump)]
    pub config: Account<'info, Config>,
    #[account(mut, seeds = [b"shipper", authority.key().as_ref()], bump = shipper.bump)]
    pub shipper: Account<'info, Shipper>,
    #[account(mut, token::mint = config.krw_mint, token::authority = authority)]
    pub shipper_ata: Account<'info, TokenAccount>,
    #[account(mut, seeds = [b"lock", shipper.key().as_ref()], bump)]
    pub lock_vault: Account<'info, TokenAccount>,
    pub token_program: Program<'info, Token>,
}

#[derive(Accounts)]
pub struct ShipperOnly<'info> {
    pub authority: Signer<'info>,
    #[account(mut, seeds = [b"shipper", authority.key().as_ref()], bump = shipper.bump)]
    pub shipper: Account<'info, Shipper>,
}

#[derive(Accounts)]
#[instruction(a: IssueArgs)]
pub struct IssueInvoice<'info> {
    #[account(mut)]
    pub carrier_authority: Signer<'info>,
    #[account(seeds = [b"config"], bump = config.bump)]
    pub config: Box<Account<'info, Config>>,
    #[account(seeds = [b"carrier", carrier_authority.key().as_ref()], bump = carrier.bump)]
    pub carrier: Box<Account<'info, Carrier>>,
    #[account(mut)]
    pub shipper: Box<Account<'info, Shipper>>,
    #[account(init, payer = carrier_authority, space = 8 + Invoice::INIT_SPACE,
        seeds = [b"inv", carrier.key().as_ref(), a.bl.as_ref(), &[MAIN], &[0u8]], bump)]
    pub invoice: Box<Account<'info, Invoice>>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct ShipperInvoice<'info> {
    pub authority: Signer<'info>,
    #[account(seeds = [b"config"], bump = config.bump)]
    pub config: Box<Account<'info, Config>>,
    #[account(mut, seeds = [b"shipper", authority.key().as_ref()], bump = shipper.bump)]
    pub shipper: Box<Account<'info, Shipper>>,
    #[account(mut, address = invoice.carrier)]
    pub carrier: Box<Account<'info, Carrier>>,
    #[account(mut, constraint = invoice.shipper == shipper.key() @ DdError::Unauthorized)]
    pub invoice: Box<Account<'info, Invoice>>,
}

#[derive(Accounts)]
#[instruction(vessel: [u8; 16])]
pub struct AttestArrival<'info> {
    #[account(mut, constraint = oracle.key() == config.oracle @ DdError::Unauthorized)]
    pub oracle: Signer<'info>,
    #[account(seeds = [b"config"], bump = config.bump)]
    pub config: Account<'info, Config>,
    #[account(init, payer = oracle, space = 8 + VesselArrival::INIT_SPACE, seeds = [b"arr", vessel.as_ref()], bump)]
    pub arrival: Account<'info, VesselArrival>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct PayAndIssueDo<'info> {
    #[account(mut)]
    pub executor: Signer<'info>,
    #[account(mut, seeds = [b"config"], bump = config.bump)]
    pub config: Box<Account<'info, Config>>,
    #[account(mut)]
    pub invoice: Box<Account<'info, Invoice>>,
    #[account(mut, address = invoice.shipper)]
    pub shipper: Box<Account<'info, Shipper>>,
    #[account(mut, address = invoice.carrier)]
    pub carrier: Box<Account<'info, Carrier>>,
    #[account(seeds = [b"arr", invoice.vessel.as_ref()], bump = arrival.bump)]
    pub arrival: Box<Account<'info, VesselArrival>>,
    #[account(init, payer = executor, space = 8 + DeliveryOrder::INIT_SPACE, seeds = [b"do", invoice.key().as_ref()], bump)]
    pub delivery_order: Box<Account<'info, DeliveryOrder>>,
    // TRANSFER 모드에서만 필요
    #[account(mut, seeds = [b"pool_vault"], bump)]
    pub pool_vault: Option<Box<Account<'info, TokenAccount>>>,
    #[account(mut)]
    pub carrier_ata: Option<Box<Account<'info, TokenAccount>>>,
    #[account(mut)]
    pub fee_ata: Option<Box<Account<'info, TokenAccount>>>,
    pub token_program: Option<Program<'info, Token>>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct MarkReleased<'info> {
    #[account(constraint = gate.key() == config.gate @ DdError::Unauthorized)]
    pub gate: Signer<'info>,
    #[account(seeds = [b"config"], bump = config.bump)]
    pub config: Account<'info, Config>,
    #[account(mut, seeds = [b"do", invoice.key().as_ref()], bump = delivery_order.bump)]
    pub delivery_order: Account<'info, DeliveryOrder>,
    #[account(mut)]
    pub invoice: Box<Account<'info, Invoice>>,
}

#[derive(Accounts)]
pub struct CarrierInvoice<'info> {
    pub carrier_authority: Signer<'info>,
    #[account(mut, seeds = [b"config"], bump = config.bump)]
    pub config: Box<Account<'info, Config>>,
    #[account(mut, seeds = [b"carrier", carrier_authority.key().as_ref()], bump = carrier.bump)]
    pub carrier: Box<Account<'info, Carrier>>,
    #[account(mut, address = invoice.shipper)]
    pub shipper: Box<Account<'info, Shipper>>,
    #[account(mut, constraint = invoice.carrier == carrier.key() @ DdError::Unauthorized)]
    pub invoice: Box<Account<'info, Invoice>>,
    #[account(mut, seeds = [b"pool_vault"], bump)]
    pub pool_vault: Option<Box<Account<'info, TokenAccount>>>,
    #[account(mut)]
    pub carrier_ata: Option<Box<Account<'info, TokenAccount>>>,
    #[account(mut)]
    pub fee_ata: Option<Box<Account<'info, TokenAccount>>>,
    pub token_program: Option<Program<'info, Token>>,
}

#[derive(Accounts)]
#[instruction(seq: u8)]
pub struct AddCharge<'info> {
    #[account(mut)]
    pub carrier_authority: Signer<'info>,
    #[account(seeds = [b"config"], bump = config.bump)]
    pub config: Box<Account<'info, Config>>,
    #[account(mut, seeds = [b"carrier", carrier_authority.key().as_ref()], bump = carrier.bump)]
    pub carrier: Box<Account<'info, Carrier>>,
    #[account(mut, address = parent.shipper)]
    pub shipper: Box<Account<'info, Shipper>>,
    #[account(constraint = parent.carrier == carrier.key() @ DdError::Unauthorized)]
    pub parent: Box<Account<'info, Invoice>>,
    #[account(init, payer = carrier_authority, space = 8 + Invoice::INIT_SPACE,
        seeds = [b"inv", carrier.key().as_ref(), parent.bl.as_ref(), &[ADJ], &[seq]], bump)]
    pub invoice: Box<Account<'info, Invoice>>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct Repay<'info> {
    pub authority: Signer<'info>,
    #[account(mut, seeds = [b"config"], bump = config.bump)]
    pub config: Box<Account<'info, Config>>,
    #[account(mut, seeds = [b"shipper", authority.key().as_ref()], bump = shipper.bump)]
    pub shipper: Box<Account<'info, Shipper>>,
    #[account(mut, constraint = invoice.shipper == shipper.key() @ DdError::Unauthorized)]
    pub invoice: Box<Account<'info, Invoice>>,
    #[account(mut)]
    pub shipper_ata: Option<Box<Account<'info, TokenAccount>>>,
    #[account(mut, seeds = [b"pool_vault"], bump)]
    pub pool_vault: Option<Box<Account<'info, TokenAccount>>>,
    pub token_program: Option<Program<'info, Token>>,
}

#[derive(Accounts)]
pub struct Liquidity<'info> {
    #[account(mut)]
    pub provider: Signer<'info>,
    #[account(mut, seeds = [b"config"], bump = config.bump)]
    pub config: Box<Account<'info, Config>>,
    #[account(mut, seeds = [b"pool_vault"], bump)]
    pub pool_vault: Box<Account<'info, TokenAccount>>,
    #[account(mut, token::mint = config.krw_mint, token::authority = provider)]
    pub provider_ata: Box<Account<'info, TokenAccount>>,
    #[account(init_if_needed, payer = provider, space = 8 + LpPosition::INIT_SPACE, seeds = [b"lp", provider.key().as_ref()], bump)]
    pub position: Box<Account<'info, LpPosition>>,
    pub token_program: Program<'info, Token>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct MarkOverdue<'info> {
    #[account(seeds = [b"config"], bump = config.bump)]
    pub config: Box<Account<'info, Config>>,
    #[account(mut)]
    pub invoice: Box<Account<'info, Invoice>>,
    #[account(mut, address = invoice.shipper)]
    pub shipper: Box<Account<'info, Shipper>>,
}

#[error_code]
#[derive(PartialEq)]
pub enum DdError {
    #[msg("권한 없는 서명자")]
    Unauthorized,
    #[msg("잘못된 값")]
    BadParam,
    #[msg("이 단계에서 쓸 수 없는 기능")]
    PhaseNotEnabled,
    #[msg("상태가 맞지 않음")]
    BadStatus,
    #[msg("가용 한도 부족")]
    LimitTooLow,
    #[msg("연체 중")]
    Overdue,
    #[msg("자동승인 규칙 없음")]
    NoRule,
    #[msg("등록되지 않은 선사")]
    CarrierNotAllowed,
    #[msg("허용되지 않은 항목")]
    ItemNotAllowed,
    #[msg("건당 상한 초과")]
    OverCap,
    #[msg("이미 반출된 D/O")]
    AlreadyReleased,
    #[msg("만기 전")]
    NotDue,
    #[msg("지급 횟수 초과")]
    TooManyDraws,
    #[msg("TRANSFER 모드에 필요한 토큰 계정이 없음")]
    MissingAccounts,
    #[msg("숫자 넘침")]
    Overflow,
    #[msg("풀 금고 잔액 부족 (빌려준 돈이 아직 안 돌아옴)")]
    PoolIlliquid,
}
