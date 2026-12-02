//! Integration tests for the Machine-side bridge program, run against a
//! real program-test validator with the real SPL token program.
//!
//! These tests exercise the full instruction path (not just the pure
//! validation functions in bridge-common): actual SPL minting, nonce PDA
//! creation, cap enforcement, pause, and the kill-switch.

use borsh::BorshDeserialize;
use bridge_common::*;
use machine_bridge::processor;
use solana_program_test::ProgramTest;
use solana_sdk::{
    account::Account,
    instruction::{AccountMeta, Instruction},
    pubkey::Pubkey,
    signature::{Keypair, Signer},
    system_instruction,
    transaction::Transaction,
};
use solana_program::program_pack::Pack;

const PROGRAM_ID_SEED: u8 = 42;

/// Fixed source-event timestamp for attestation fixtures (A-F1 fix,
/// 2026-11-20: expiry is timestamp-based). Tests pin the Clock
/// sysvar's unix_timestamp with `set_clock_ts`; `warp_to_slot` is
/// still used for the slot-based cap windows and does not move the
/// timestamp reliably.
const TEST_SOURCE_TS: i64 = 1_700_000_000;
/// The destination "now" the suites pin before attestation-bearing
/// sends: one minute after the fixture source event, far inside the
/// fixtures' 40,000-second expiry window.
const TEST_NOW: i64 = TEST_SOURCE_TS + 60;

/// Set the Clock sysvar's unix_timestamp (slot untouched) and prove
/// it landed by reading the sysvar back. If this assert ever fires,
/// `set_sysvar` is not taking effect in this program-test version —
/// stop and escalate; do not fall back to warp_to_slot silently.
async fn set_clock_ts(env: &mut Env, ts: i64) {
    let mut clock: solana_program::clock::Clock =
        env.context.banks_client.get_sysvar().await.unwrap();
    clock.unix_timestamp = ts;
    env.context.set_sysvar(&clock);
    let readback: solana_program::clock::Clock =
        env.context.banks_client.get_sysvar().await.unwrap();
    assert_eq!(
        readback.unix_timestamp, ts,
        "harness clock probe: set_sysvar did not take effect"
    );
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn program_id() -> Pubkey {
    Pubkey::new_from_array([PROGRAM_ID_SEED; 32])
}

fn relayer_keypairs() -> [Keypair; 5] {
    [
        Keypair::new(),
        Keypair::new(),
        Keypair::new(),
        Keypair::new(),
        Keypair::new(),
    ]
}

fn admin_keypairs() -> [Keypair; 3] {
    [Keypair::new(), Keypair::new(), Keypair::new()]
}

fn relayer_pubkeys(keys: &[Keypair; 5]) -> [Pubkey; 5] {
    let mut out = [Pubkey::default(); 5];
    for (i, k) in keys.iter().enumerate() {
        out[i] = k.pubkey();
    }
    out
}

fn admin_pubkeys(keys: &[Keypair; 3]) -> [Pubkey; 3] {
    let mut out = [Pubkey::default(); 3];
    for (i, k) in keys.iter().enumerate() {
        out[i] = k.pubkey();
    }
    out
}

fn sign_attestation(msg: &BridgeMessage, keys: &[Keypair], n: usize) -> Vec<RelayerSignature> {
    let hash = msg.hash();
    keys.iter()
        .take(n)
        .map(|k| {
            let sig = k.sign_message(&hash);
            let mut bytes = [0u8; 64];
            bytes.copy_from_slice(sig.as_ref());
            RelayerSignature {
                relayer: k.pubkey(),
                signature: bytes,
            }
        })
        .collect()
}

fn test_message(nonce: u64, amount: u64, recipient: Pubkey, source_mint: Pubkey) -> BridgeMessage {
    BridgeMessage {
        version: MESSAGE_VERSION,
        source_chain: CHAIN_SOLANA,
        dest_chain: CHAIN_MACHINE,
        nonce,
        source_mint,
        sender: Pubkey::new_unique(),
        recipient,
        amount,
        source_tx: [7u8; 64],
        source_slot: 100,
        expiry_timestamp: TEST_SOURCE_TS + 40_000,
        source_timestamp: TEST_SOURCE_TS,
    }
}

struct Env {
    context: solana_program_test::ProgramTestContext,
    relayers: [Keypair; 5],
    admins: [Keypair; 3],
    wrapped_mint: Pubkey,
    recipient: Keypair,
    recipient_token_account: Pubkey,
}

/// Native (builtin) wrapper for the SPL Token program, as a fn pointer.
///
/// `ProgramTest::add_builtin_program` takes a bare fn pointer, while the
/// `processor!` macro yields an `Option<closure>` whose lifetime is not
/// higher-ranked, so the macro cannot be used here directly. This is the
/// same body the macro generates.
fn spl_token_builtin<'a>(
    vm: *mut solana_program_test::EbpfVm<'a, solana_program_test::InvokeContext<'static>>,
    _arg0: u64,
    _arg1: u64,
    _arg2: u64,
    _arg3: u64,
    _arg4: u64,
) {
    let vm = unsafe {
        &mut *((vm as *mut u64)
            .offset(-(solana_program_test::get_runtime_environment_key() as isize))
            as *mut solana_program_test::EbpfVm<solana_program_test::InvokeContext>)
    };
    vm.program_result = solana_program_test::invoke_builtin_function(
        spl_token::processor::Processor::process,
        vm.context_object_pointer,
    )
    .map_err(|err| solana_program_test::EbpfError::SyscallError(err))
    .into();
}

/// The program's ProgramData address under the BPF upgradeable
/// loader — where `verify_upgrade_authority` looks for the upgrade
/// authority `Initialize` is bound to (self-audit F-1).
#[allow(deprecated)]
fn programdata_address() -> Pubkey {
    solana_program::bpf_loader_upgradeable::get_program_data_address(&program_id())
}

/// Seed a ProgramData account naming `authority` as the program's
/// upgrade authority. The bytes are the loader's bincode layout —
/// variant tag 3 (ProgramData), slot, option tag, authority — the
/// layout bridge-common parses. Native program-test has no real
/// loader state for a `processor!` program, so the account is
/// constructed directly (the harness CAN supply it; the check is
/// fully exercised).
#[allow(deprecated)]
fn seed_programdata(test: &mut ProgramTest, authority: &Pubkey) {
    let mut data = vec![0u8; 45];
    data[0..4].copy_from_slice(&3u32.to_le_bytes());
    data[12] = 1;
    data[13..45].copy_from_slice(authority.as_ref());
    test.add_account(
        programdata_address(),
        Account {
            lamports: 10_000_000,
            data,
            owner: solana_program::bpf_loader_upgradeable::id(),
            executable: false,
            rent_epoch: 0,
        },
    );
}

/// Build the Initialize instruction (account list per the F-1
/// layout: payer, config, wrapped mint, system program,
/// programdata).
fn initialize_ix(
    payer: &Pubkey,
    relayers: [Pubkey; 5],
    admins: [Pubkey; 3],
    wrapped_mint: Pubkey,
    source_mint: Pubkey,
    per_tx_cap: u64,
    daily_cap: u64,
) -> Instruction {
    let program_id = program_id();
    let (config_pda, _) = config_pda(&program_id);
    Instruction::new_with_borsh(
        program_id,
        &MachineInstruction::Initialize {
            relayers,
            admins,
            wrapped_mint,
            source_mint,
            per_tx_cap,
            daily_cap,
        },
        vec![
            AccountMeta::new(*payer, true),
            AccountMeta::new(config_pda, false),
            AccountMeta::new_readonly(wrapped_mint, false),
            AccountMeta::new_readonly(solana_sdk::system_program::id(), false),
            AccountMeta::new_readonly(programdata_address(), false),
        ],
    )
}

async fn setup(per_tx_cap: u64, daily_cap: u64) -> Env {
    let program_id = program_id();
    let deployer = Keypair::new();
    let mut program_test = ProgramTest::new(
        "machine_bridge",
        program_id,
        solana_program_test::processor!(processor::process),
    );
    // SPL Token is a builtin (native) program on-chain, so register it as a
    // builtin: `add_program` would panic in SBF mode (BPF_OUT_DIR set) because
    // no spl_token.so exists to load.
    program_test.add_builtin_program("spl_token", spl_token::id(), spl_token_builtin);
    // The deployer is the program's upgrade authority; Initialize
    // is bound to it (self-audit F-1).
    seed_programdata(&mut program_test, &deployer.pubkey());
    let mut context = program_test.start_with_context().await;
    let recent_blockhash = context.last_blockhash;

    // Fund the deployer so it can pay the config account's rent.
    let fund_tx = Transaction::new_signed_with_payer(
        &[system_instruction::transfer(
            &context.payer.pubkey(),
            &deployer.pubkey(),
            1_000_000_000,
        )],
        Some(&context.payer.pubkey()),
        &[&context.payer],
        recent_blockhash,
    );
    context.banks_client.process_transaction(fund_tx).await.unwrap();

    let relayers = relayer_keypairs();
    let admins = admin_keypairs();
    let recipient = Keypair::new();
    let (authority_pda, _) = authority_pda(&program_id);

    // Wrapped mint, mint authority = bridge-authority PDA.
    let wrapped_mint = create_mint(
        &mut context.banks_client,
        &context.payer,
        &recent_blockhash,
        &authority_pda,
        Some(&authority_pda),
        6,
    )
    .await;
    let recipient_token_account = create_token_account(
        &mut context.banks_client,
        &context.payer,
        &recent_blockhash,
        &wrapped_mint,
        &recipient.pubkey(),
    )
    .await;

    // Initialize the bridge config (as the upgrade authority).
    let init_ix = initialize_ix(
        &deployer.pubkey(),
        relayer_pubkeys(&relayers),
        admin_pubkeys(&admins),
        wrapped_mint,
        wrapped_mint,
        per_tx_cap,
        daily_cap,
    );
    let tx = Transaction::new_signed_with_payer(
        &[init_ix],
        Some(&context.payer.pubkey()),
        &[&context.payer, &deployer],
        recent_blockhash,
    );
    context.banks_client.process_transaction(tx).await.unwrap();

    let mut env = Env {
        context,
        relayers,
        admins,
        wrapped_mint,
        recipient,
        recipient_token_account,
    };
    // Pin the destination clock for every attestation-bearing test
    // (see TEST_NOW). The harness clock starts at wall-clock time,
    // which is years past the fixtures' expiry window.
    set_clock_ts(&mut env, TEST_NOW).await;
    env
}

async fn create_mint(
    banks_client: &mut solana_program_test::BanksClient,
    payer: &Keypair,
    recent_blockhash: &solana_sdk::hash::Hash,
    mint_authority: &Pubkey,
    freeze_authority: Option<&Pubkey>,
    decimals: u8,
) -> Pubkey {
    let mint = Keypair::new();
    let rent = banks_client.get_rent().await.unwrap();
    let lamports = rent.minimum_balance(spl_token::state::Mint::LEN);
    let tx = Transaction::new_signed_with_payer(
        &[
            system_instruction::create_account(
                &payer.pubkey(),
                &mint.pubkey(),
                lamports,
                spl_token::state::Mint::LEN as u64,
                &spl_token::id(),
            ),
            spl_token::instruction::initialize_mint(
                &spl_token::id(),
                &mint.pubkey(),
                mint_authority,
                freeze_authority,
                decimals,
            )
            .unwrap(),
        ],
        Some(&payer.pubkey()),
        &[&payer, &mint],
        *recent_blockhash,
    );
    banks_client.process_transaction(tx).await.unwrap();
    mint.pubkey()
}

async fn create_token_account(
    banks_client: &mut solana_program_test::BanksClient,
    payer: &Keypair,
    recent_blockhash: &solana_sdk::hash::Hash,
    mint: &Pubkey,
    owner: &Pubkey,
) -> Pubkey {
    let account = Keypair::new();
    let rent = banks_client.get_rent().await.unwrap();
    let lamports = rent.minimum_balance(spl_token::state::Account::LEN);
    let tx = Transaction::new_signed_with_payer(
        &[
            system_instruction::create_account(
                &payer.pubkey(),
                &account.pubkey(),
                lamports,
                spl_token::state::Account::LEN as u64,
                &spl_token::id(),
            ),
            spl_token::instruction::initialize_account(
                &spl_token::id(),
                &account.pubkey(),
                mint,
                owner,
            )
            .unwrap(),
        ],
        Some(&payer.pubkey()),
        &[&payer, &account],
        *recent_blockhash,
    );
    banks_client.process_transaction(tx).await.unwrap();
    account.pubkey()
}

async fn token_balance(banks_client: &mut solana_program_test::BanksClient, token_account: &Pubkey) -> u64 {
    let acc: Account = banks_client
        .get_account(*token_account)
        .await
        .unwrap()
        .unwrap();
    let state = spl_token::state::Account::unpack(&acc.data).unwrap();
    state.amount
}

async fn send_mint(
    env: &mut Env,
    message: BridgeMessage,
    signatures: Vec<RelayerSignature>,
) -> Result<(), solana_program_test::BanksClientError> {
    let program_id = program_id();
    let (config_pda, _) = config_pda(&program_id);
    let (nonce_pda, _) = nonce_pda(&program_id, DIR_SOLANA_TO_MACHINE, message.nonce);
    let (receipt_pda, _) = receipt_pda(&program_id, DIR_SOLANA_TO_MACHINE, message.nonce);
    let (authority_pda, _) = authority_pda(&program_id);
    let blockhash = env.context.banks_client.get_latest_blockhash().await.unwrap();
    let ed25519_ix = build_ed25519_instruction(&message.hash(), &signatures);
    let ix = Instruction::new_with_borsh(
        program_id,
        &MachineInstruction::MintWrapped { message },
        vec![
            AccountMeta::new(config_pda, false),
            AccountMeta::new(nonce_pda, false),
            AccountMeta::new(env.wrapped_mint, false),
            AccountMeta::new(env.recipient_token_account, false),
            AccountMeta::new_readonly(authority_pda, false),
            AccountMeta::new(env.context.payer.pubkey(), true),
            AccountMeta::new_readonly(spl_token::id(), false),
            AccountMeta::new_readonly(solana_sdk::system_program::id(), false),
            AccountMeta::new_readonly(solana_sdk::sysvar::instructions::id(), false),
            AccountMeta::new(receipt_pda, false),
        ],
    );
    let tx = Transaction::new_signed_with_payer(
        &[ed25519_ix, ix],
        Some(&env.context.payer.pubkey()),
        &[&env.context.payer],
        blockhash,
    );
    env.context.banks_client.process_transaction(tx).await
}

async fn warp(env: &mut Env) {
    // Advance the slot so the next transaction gets a fresh blockhash.
    // program-test reuses the blockhash within a slot, and the bank
    // returns the cached success for a transaction with an identical
    // signature instead of re-executing it — a replay test would pass
    // vacuously without this.
    env.context.warp_to_slot(100).unwrap();
}

fn assert_custom_error(
    result: Result<(), solana_program_test::BanksClientError>,
    expected: BridgeError,
) {
    let err = result.expect_err("expected the transaction to fail");
    let msg = format!("{:?}", err);
    assert!(
        msg.contains(&format!("Custom({})", expected as u32)),
        "expected Custom({}) for {:?}, got: {}",
        expected as u32,
        expected,
        msg
    );
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn valid_3_of_5_claim_mints() {
    let mut env = setup(100_000, 500_000).await;
    let msg = test_message(1, 50_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    send_mint(&mut env, msg, sigs).await.unwrap();
    assert_eq!(
        token_balance(&mut env.context.banks_client, &env.recipient_token_account).await,
        50_000
    );
}

#[tokio::test]
async fn replay_of_used_nonce_fails() {
    let mut env = setup(100_000, 500_000).await;
    let msg = test_message(1, 50_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    send_mint(&mut env, msg.clone(), sigs.clone()).await.unwrap();
    warp(&mut env).await;
    let again = send_mint(&mut env, msg, sigs).await;
    assert_custom_error(again, BridgeError::NonceAlreadyProcessed);
    assert_eq!(
        token_balance(&mut env.context.banks_client, &env.recipient_token_account).await,
        50_000
    );
}

#[tokio::test]
async fn two_of_5_claim_fails() {
    let mut env = setup(100_000, 500_000).await;
    let msg = test_message(1, 50_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs = sign_attestation(&msg, &env.relayers, 2);
    let result = send_mint(&mut env, msg, sigs).await;
    assert_custom_error(result, BridgeError::QuorumNotReached);
    assert_eq!(
        token_balance(&mut env.context.banks_client, &env.recipient_token_account).await,
        0
    );
}

#[tokio::test]
async fn over_per_tx_cap_fails() {
    let mut env = setup(100_000, 500_000).await;
    let msg = test_message(1, 100_001, env.recipient.pubkey(), env.wrapped_mint);
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    let result = send_mint(&mut env, msg, sigs).await;
    assert_custom_error(result, BridgeError::AmountExceedsPerTxCap);
}

#[tokio::test]
async fn over_daily_cap_fails() {
    let mut env = setup(400_000, 500_000).await;
    let msg1 = test_message(1, 400_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs1 = sign_attestation(&msg1, &env.relayers, 3);
    send_mint(&mut env, msg1, sigs1).await.unwrap();
    // Second mint is within the per-tx cap but pushes the day over 500k.
    let msg2 = test_message(2, 200_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs2 = sign_attestation(&msg2, &env.relayers, 3);
    let result = send_mint(&mut env, msg2, sigs2).await;
    assert_custom_error(result, BridgeError::AmountExceedsDailyCap);
    assert_eq!(
        token_balance(&mut env.context.banks_client, &env.recipient_token_account).await,
        400_000
    );
}

#[tokio::test]
async fn paused_bridge_rejects_mints() {
    let mut env = setup(100_000, 500_000).await;
    let program_id = program_id();
    let (config_pda, _) = config_pda(&program_id);
    // Pause with 2 relayer signers.
    let blockhash = env.context.banks_client.get_latest_blockhash().await.unwrap();
    let pause_ix = Instruction::new_with_borsh(
        program_id,
        &MachineInstruction::Pause,
        vec![
            AccountMeta::new(config_pda, false),
            AccountMeta::new_readonly(env.relayers[0].pubkey(), true),
            AccountMeta::new_readonly(env.relayers[1].pubkey(), true),
        ],
    );
    let tx = Transaction::new_signed_with_payer(
        &[pause_ix],
        Some(&env.context.payer.pubkey()),
        &[&env.context.payer, &env.relayers[0], &env.relayers[1]],
        blockhash,
    );
    env.context.banks_client.process_transaction(tx).await.unwrap();

    let msg = test_message(1, 50_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    let result = send_mint(&mut env, msg, sigs).await;
    assert_custom_error(result, BridgeError::BridgePaused);

    // Relayers cannot unpause (BRIDGE.md 4.3: multisig-only).
    let blockhash = env.context.banks_client.get_latest_blockhash().await.unwrap();
    let unpause_ix = Instruction::new_with_borsh(
        program_id,
        &MachineInstruction::Unpause,
        vec![
            AccountMeta::new(config_pda, false),
            AccountMeta::new_readonly(env.relayers[0].pubkey(), true),
            AccountMeta::new_readonly(env.relayers[1].pubkey(), true),
        ],
    );
    let tx = Transaction::new_signed_with_payer(
        &[unpause_ix],
        Some(&env.context.payer.pubkey()),
        &[&env.context.payer, &env.relayers[0], &env.relayers[1]],
        blockhash,
    );
    let result = env.context.banks_client.process_transaction(tx).await;
    assert_custom_error(result, BridgeError::Unauthorized);

    // Two admins can unpause; minting works again.
    let blockhash = env.context.banks_client.get_latest_blockhash().await.unwrap();
    let unpause_ix = Instruction::new_with_borsh(
        program_id,
        &MachineInstruction::Unpause,
        vec![
            AccountMeta::new(config_pda, false),
            AccountMeta::new_readonly(env.admins[0].pubkey(), true),
            AccountMeta::new_readonly(env.admins[1].pubkey(), true),
        ],
    );
    let tx = Transaction::new_signed_with_payer(
        &[unpause_ix],
        Some(&env.context.payer.pubkey()),
        &[&env.context.payer, &env.admins[0], &env.admins[1]],
        blockhash,
    );
    env.context.banks_client.process_transaction(tx).await.unwrap();

    let msg = test_message(1, 50_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    send_mint(&mut env, msg, sigs).await.unwrap();
    assert_eq!(
        token_balance(&mut env.context.banks_client, &env.recipient_token_account).await,
        50_000
    );
}

#[tokio::test]
async fn kill_switch_is_permanent_and_burns_stay_open() {
    let mut env = setup(100_000, 500_000).await;
    // Mint some tokens first so there is something to burn after the kill.
    let msg = test_message(1, 50_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    send_mint(&mut env, msg, sigs).await.unwrap();

    let program_id = program_id();
    let (config_pda, _) = config_pda(&program_id);
    let blockhash = env.context.banks_client.get_latest_blockhash().await.unwrap();
    let kill_ix = Instruction::new_with_borsh(
        program_id,
        &MachineInstruction::KillSwitch,
        vec![
            AccountMeta::new(config_pda, false),
            AccountMeta::new_readonly(env.admins[0].pubkey(), true),
            AccountMeta::new_readonly(env.admins[1].pubkey(), true),
        ],
    );
    let tx = Transaction::new_signed_with_payer(
        &[kill_ix],
        Some(&env.context.payer.pubkey()),
        &[&env.context.payer, &env.admins[0], &env.admins[1]],
        blockhash,
    );
    env.context.banks_client.process_transaction(tx).await.unwrap();

    // Minting is dead forever.
    let msg2 = test_message(2, 10_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs2 = sign_attestation(&msg2, &env.relayers, 3);
    let result = send_mint(&mut env, msg2, sigs2).await;
    assert_custom_error(result, BridgeError::BridgeKilled);

    // Burning (the exit path) still works.
    send_burn(&mut env, 1, 20_000).await.unwrap();
    assert_eq!(
        token_balance(&mut env.context.banks_client, &env.recipient_token_account).await,
        30_000
    );
}

#[tokio::test]
async fn kill_switch_requires_admin_multisig_and_survives_unpause() {
    // The kill switch is the one irreversible governance action in
    // the bridge, and the existing kill test pins only its happy
    // path (two admins engage it; minting stops; burns stay open).
    // An irreversible switch needs its gating and its permanence
    // pinned just as hard: who cannot engage it, that a failed
    // attempt changes nothing, and that no later instruction —
    // above all Unpause, the one that revives a paused bridge —
    // can bring minting back. Pins: one admin is below the 2-of-3
    // threshold (Unauthorized); two relayers cannot kill (they may
    // pause, but pausing is reversible and killing is not —
    // governance stays with the admin multisig); the failed
    // attempts leave minting untouched; a valid 2-of-3 kill then
    // engages; and a full pause → admin-unpause cycle afterwards
    // still leaves minting dead (BridgeKilled), while the burn
    // exit path stays open throughout.
    let mut env = setup(100_000, 500_000).await;
    let program_id = program_id();
    let (config_pda, _) = config_pda(&program_id);

    fn admin_ix(
        program_id: Pubkey,
        config: Pubkey,
        signer_pubs: &[Pubkey],
        ix_data: &MachineInstruction,
    ) -> Instruction {
        let mut metas = vec![AccountMeta::new(config, false)];
        for p in signer_pubs {
            metas.push(AccountMeta::new_readonly(*p, true));
        }
        Instruction::new_with_borsh(program_id, ix_data, metas)
    }
    async fn send_signed(
        env: &mut Env,
        ix: Instruction,
        admin_idx: &[usize],
        relayer_idx: &[usize],
    ) -> Result<(), solana_program_test::BanksClientError> {
        let blockhash = env
            .context
            .banks_client
            .get_latest_blockhash()
            .await
            .unwrap();
        let mut all: Vec<&Keypair> = vec![&env.context.payer];
        for &i in admin_idx {
            all.push(&env.admins[i]);
        }
        for &i in relayer_idx {
            all.push(&env.relayers[i]);
        }
        let tx = Transaction::new_signed_with_payer(
            &[ix],
            Some(&env.context.payer.pubkey()),
            &all,
            blockhash,
        );
        env.context.banks_client.process_transaction(tx).await
    }
    let admin_pubs: Vec<Pubkey> = env.admins.iter().map(|k| k.pubkey()).collect();
    let relayer_pubs: Vec<Pubkey> = env.relayers.iter().map(|k| k.pubkey()).collect();

    // Something to burn later, whatever happens to minting.
    let msg = test_message(1, 50_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    send_mint(&mut env, msg, sigs).await.unwrap();

    // One admin is below the 2-of-3 threshold.
    let ix = admin_ix(
        program_id,
        config_pda,
        &admin_pubs[..1],
        &MachineInstruction::KillSwitch,
    );
    let result = send_signed(&mut env, ix, &[0], &[]).await;
    assert_custom_error(result, BridgeError::Unauthorized);

    // Relayers operate the bridge; they do not hold its kill switch.
    let ix = admin_ix(
        program_id,
        config_pda,
        &relayer_pubs[..2],
        &MachineInstruction::KillSwitch,
    );
    let result = send_signed(&mut env, ix, &[], &[0, 1]).await;
    assert_custom_error(result, BridgeError::Unauthorized);

    // Neither failed attempt engaged anything: minting still works.
    let msg = test_message(2, 10_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    send_mint(&mut env, msg, sigs).await.unwrap();

    // A valid 2-of-3 admin kill engages.
    let ix = admin_ix(
        program_id,
        config_pda,
        &admin_pubs[..2],
        &MachineInstruction::KillSwitch,
    );
    send_signed(&mut env, ix, &[0, 1], &[]).await.unwrap();

    let msg = test_message(3, 10_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    let result = send_mint(&mut env, msg, sigs).await;
    assert_custom_error(result, BridgeError::BridgeKilled);

    // The revival attempt: a full pause → unpause cycle, each step
    // with its proper authority. Unpause revives a paused bridge;
    // it must not revive a killed one — the flags are separate and
    // nothing clears `killed`.
    let ix = admin_ix(
        program_id,
        config_pda,
        &relayer_pubs[..2],
        &MachineInstruction::Pause,
    );
    send_signed(&mut env, ix, &[], &[0, 1]).await.unwrap();
    let ix = admin_ix(
        program_id,
        config_pda,
        &admin_pubs[..2],
        &MachineInstruction::Unpause,
    );
    send_signed(&mut env, ix, &[0, 1], &[]).await.unwrap();

    let msg = test_message(3, 10_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    let result = send_mint(&mut env, msg, sigs).await;
    assert_custom_error(result, BridgeError::BridgeKilled);

    // The exit path is still open after the whole sequence.
    send_burn(&mut env, 1, 20_000).await.unwrap();
    assert_eq!(
        token_balance(&mut env.context.banks_client, &env.recipient_token_account).await,
        40_000
    );
}

#[tokio::test]
async fn pause_requires_two_signers_and_admins_can_pause() {
    // Pause is the bridge's emergency brake, and BRIDGE.md 4.3
    // gives it a dual threshold: 2-of-3 admins OR any 2 of 5
    // relayers. Every existing pause test uses the relayer pair
    // only, so neither threshold edge was pinned: a single signer
    // from either set must not be able to halt the bridge alone
    // (one compromised or panicked key stopping all crossings is
    // its own incident), and the admin path — the one governance
    // would actually use if the relayer set itself were the
    // problem — must work. Pins: 1 relayer fails (Unauthorized);
    // 1 admin fails (Unauthorized); the failed attempts leave the
    // bridge unpaused (a mint still succeeds); 2 admins pause;
    // minting is refused while paused (BridgePaused); 2 admins
    // unpause and minting resumes.
    let mut env = setup(100_000, 500_000).await;
    let program_id = program_id();
    let (config_pda, _) = config_pda(&program_id);

    fn pause_ix(
        program_id: Pubkey,
        config: Pubkey,
        signer_pubs: &[Pubkey],
        ix_data: &MachineInstruction,
    ) -> Instruction {
        let mut metas = vec![AccountMeta::new(config, false)];
        for p in signer_pubs {
            metas.push(AccountMeta::new_readonly(*p, true));
        }
        Instruction::new_with_borsh(program_id, ix_data, metas)
    }
    async fn send_signed(
        env: &mut Env,
        ix: Instruction,
        admin_idx: &[usize],
        relayer_idx: &[usize],
    ) -> Result<(), solana_program_test::BanksClientError> {
        let blockhash = env
            .context
            .banks_client
            .get_latest_blockhash()
            .await
            .unwrap();
        let mut all: Vec<&Keypair> = vec![&env.context.payer];
        for &i in admin_idx {
            all.push(&env.admins[i]);
        }
        for &i in relayer_idx {
            all.push(&env.relayers[i]);
        }
        let tx = Transaction::new_signed_with_payer(
            &[ix],
            Some(&env.context.payer.pubkey()),
            &all,
            blockhash,
        );
        env.context.banks_client.process_transaction(tx).await
    }
    let admin_pubs: Vec<Pubkey> = env.admins.iter().map(|k| k.pubkey()).collect();
    let relayer_pubs: Vec<Pubkey> = env.relayers.iter().map(|k| k.pubkey()).collect();

    // One relayer is below the 2-of-5 pause threshold.
    let ix = pause_ix(
        program_id,
        config_pda,
        &relayer_pubs[..1],
        &MachineInstruction::Pause,
    );
    let result = send_signed(&mut env, ix, &[], &[0]).await;
    assert_custom_error(result, BridgeError::Unauthorized);

    // One admin is below the 2-of-3 pause threshold.
    let ix = pause_ix(
        program_id,
        config_pda,
        &admin_pubs[..1],
        &MachineInstruction::Pause,
    );
    let result = send_signed(&mut env, ix, &[0], &[]).await;
    assert_custom_error(result, BridgeError::Unauthorized);

    // Neither failed attempt paused anything: minting still works.
    let msg = test_message(1, 50_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    send_mint(&mut env, msg, sigs).await.unwrap();

    // Two admins can pause — the governance path, not just the
    // relayer path every other pause test uses.
    let ix = pause_ix(
        program_id,
        config_pda,
        &admin_pubs[..2],
        &MachineInstruction::Pause,
    );
    send_signed(&mut env, ix, &[0, 1], &[]).await.unwrap();

    let msg = test_message(2, 10_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    let result = send_mint(&mut env, msg, sigs).await;
    assert_custom_error(result, BridgeError::BridgePaused);

    // Two admins unpause; the refused mint now succeeds (its nonce
    // was not consumed by the paused attempt).
    let ix = pause_ix(
        program_id,
        config_pda,
        &admin_pubs[..2],
        &MachineInstruction::Unpause,
    );
    send_signed(&mut env, ix, &[0, 1], &[]).await.unwrap();

    let msg = test_message(2, 10_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    send_mint(&mut env, msg, sigs).await.unwrap();
    assert_eq!(
        token_balance(&mut env.context.banks_client, &env.recipient_token_account).await,
        60_000
    );
}

#[tokio::test]
async fn admin_signatures_cannot_mint() {
    // There is no admin mint instruction. An attestation "signed" by
    // admins instead of relayers must fail as unknown relayers.
    let mut env = setup(100_000, 500_000).await;
    let msg = test_message(1, 50_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs = sign_attestation(&msg, &env.admins, 3);
    let result = send_mint(&mut env, msg, sigs).await;
    assert_custom_error(result, BridgeError::UnknownRelayer);
    assert_eq!(
        token_balance(&mut env.context.banks_client, &env.recipient_token_account).await,
        0
    );
}

async fn send_burn(
    env: &mut Env,
    nonce: u64,
    amount: u64,
) -> Result<(), solana_program_test::BanksClientError> {
    let program_id = program_id();
    let (config_pda, _) = config_pda(&program_id);
    let (record_pda, _) = nonce_pda(&program_id, DIR_MACHINE_TO_SOLANA, nonce);
    let blockhash = env.context.banks_client.get_latest_blockhash().await.unwrap();
    let burn_ix = Instruction::new_with_borsh(
        program_id,
        &MachineInstruction::Burn {
            amount,
            destination: Pubkey::new_unique(),
            nonce,
        },
        vec![
            AccountMeta::new(config_pda, false),
            AccountMeta::new(env.recipient_token_account, false),
            AccountMeta::new(env.wrapped_mint, false),
            AccountMeta::new(record_pda, false),
            AccountMeta::new_readonly(env.recipient.pubkey(), true),
            AccountMeta::new(env.context.payer.pubkey(), true),
            AccountMeta::new_readonly(spl_token::id(), false),
            AccountMeta::new_readonly(solana_sdk::system_program::id(), false),
        ],
    );
    let tx = Transaction::new_signed_with_payer(
        &[burn_ix],
        Some(&env.context.payer.pubkey()),
        &[&env.context.payer, &env.recipient],
        blockhash,
    );
    env.context.banks_client.process_transaction(tx).await
}

#[tokio::test]
async fn burn_records_event_and_rejects_replay() {
    let mut env = setup(100_000, 500_000).await;
    let msg = test_message(1, 50_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    send_mint(&mut env, msg, sigs).await.unwrap();

    send_burn(&mut env, 1, 10_000).await.unwrap();
    assert_eq!(
        token_balance(&mut env.context.banks_client, &env.recipient_token_account).await,
        40_000
    );
    warp(&mut env).await;
    let again = send_burn(&mut env, 1, 10_000).await;
    assert_custom_error(again, BridgeError::NonceAlreadyProcessed);
}

#[tokio::test]
async fn reordered_signatures_still_mint() {
    let mut env = setup(100_000, 500_000).await;
    let msg = test_message(1, 50_000, env.recipient.pubkey(), env.wrapped_mint);
    let mut sigs = sign_attestation(&msg, &env.relayers, 3);
    sigs.reverse();
    send_mint(&mut env, msg, sigs).await.unwrap();
    assert_eq!(
        token_balance(&mut env.context.banks_client, &env.recipient_token_account).await,
        50_000
    );
}

#[tokio::test]
async fn duplicate_relayer_signature_counts_once() {
    let mut env = setup(100_000, 500_000).await;
    let msg = test_message(1, 50_000, env.recipient.pubkey(), env.wrapped_mint);
    // Relayer 0 twice plus relayer 1 once: three signature entries but
    // only two distinct relayers — quorum (3) must not be reached.
    let mut sigs = sign_attestation(&msg, &env.relayers[0..1], 1);
    sigs.extend(sign_attestation(&msg, &env.relayers[0..2], 2));
    assert_eq!(sigs.len(), 3);
    let result = send_mint(&mut env, msg, sigs).await;
    assert_custom_error(result, BridgeError::QuorumNotReached);
}

#[tokio::test]
async fn mint_at_expiry_boundary() {
    let mut env = setup(100_000, 500_000).await;
    // At the exact expiry timestamp the attestation is still valid
    // (rejection is current_timestamp > expiry_timestamp). The
    // suite clock is pinned at TEST_NOW (see setup).
    let mut msg = test_message(1, 1_000, env.recipient.pubkey(), env.wrapped_mint);
    msg.expiry_timestamp = TEST_NOW;
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    send_mint(&mut env, msg, sigs).await.unwrap();
    // One second past expiry, the same-shaped attestation is dead.
    let mut msg2 = test_message(2, 1_000, env.recipient.pubkey(), env.wrapped_mint);
    msg2.expiry_timestamp = TEST_NOW - 1;
    let sigs2 = sign_attestation(&msg2, &env.relayers, 3);
    let result = send_mint(&mut env, msg2, sigs2).await;
    assert_custom_error(result, BridgeError::ExpiredAttestation);
}

#[tokio::test]
async fn large_nonce_gap_mints() {
    let mut env = setup(100_000, 500_000).await;
    // Nonces are PDA-keyed, not sequential: a jump from 1 to 1,000,000
    // is fine (the source chain's relayers own nonce assignment).
    let msg = test_message(1, 1_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    send_mint(&mut env, msg, sigs).await.unwrap();
    let msg2 = test_message(1_000_000, 1_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs2 = sign_attestation(&msg2, &env.relayers, 3);
    send_mint(&mut env, msg2, sigs2).await.unwrap();
    assert_eq!(
        token_balance(&mut env.context.banks_client, &env.recipient_token_account).await,
        2_000
    );
}

#[tokio::test]
async fn compute_units_mint_wrapped() {
    // Measurement test: prints the compute units a full MintWrapped
    // (ed25519 precompile + bridge instruction) consumes, for the
    // record in bridge/VERIFY.md. The bound is a sanity ceiling, not
    // a target.
    let env = setup(100_000, 500_000).await;
    let msg = test_message(1, 50_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    let program_id = program_id();
    let (config_pda, _) = config_pda(&program_id);
    let (nonce_pda, _) = nonce_pda(&program_id, DIR_SOLANA_TO_MACHINE, msg.nonce);
    let (receipt_pda, _) = receipt_pda(&program_id, DIR_SOLANA_TO_MACHINE, msg.nonce);
    let (authority_pda, _) = authority_pda(&program_id);
    let blockhash = env.context.banks_client.get_latest_blockhash().await.unwrap();
    let ed25519_ix = build_ed25519_instruction(&msg.hash(), &sigs);
    let ix = Instruction::new_with_borsh(
        program_id,
        &MachineInstruction::MintWrapped { message: msg },
        vec![
            AccountMeta::new(config_pda, false),
            AccountMeta::new(nonce_pda, false),
            AccountMeta::new(env.wrapped_mint, false),
            AccountMeta::new(env.recipient_token_account, false),
            AccountMeta::new_readonly(authority_pda, false),
            AccountMeta::new(env.context.payer.pubkey(), true),
            AccountMeta::new_readonly(spl_token::id(), false),
            AccountMeta::new_readonly(solana_sdk::system_program::id(), false),
            AccountMeta::new_readonly(solana_sdk::sysvar::instructions::id(), false),
            AccountMeta::new(receipt_pda, false),
        ],
    );
    let tx = Transaction::new_signed_with_payer(
        &[ed25519_ix, ix],
        Some(&env.context.payer.pubkey()),
        &[&env.context.payer],
        blockhash,
    );
    let result = env
        .context
        .banks_client
        .process_transaction_with_metadata(tx)
        .await
        .unwrap();
    result.result.unwrap();
    let cu = result.metadata.unwrap().compute_units_consumed;
    println!("CU MintWrapped (3-of-5, execution CU; +7,200 precompile charge on-chain): {cu}");
    assert!(cu < 200_000, "MintWrapped CU unexpectedly high: {cu}");
}

async fn send_mint_to(
    env: &mut Env,
    message: BridgeMessage,
    signatures: Vec<RelayerSignature>,
    destination: Pubkey,
) -> Result<(), solana_program_test::BanksClientError> {
    let program_id = program_id();
    let (config_pda, _) = config_pda(&program_id);
    let (nonce_pda, _) = nonce_pda(&program_id, DIR_SOLANA_TO_MACHINE, message.nonce);
    let (receipt_pda, _) = receipt_pda(&program_id, DIR_SOLANA_TO_MACHINE, message.nonce);
    let (authority_pda, _) = authority_pda(&program_id);
    let blockhash = env.context.banks_client.get_latest_blockhash().await.unwrap();
    let ed25519_ix = build_ed25519_instruction(&message.hash(), &signatures);
    let ix = Instruction::new_with_borsh(
        program_id,
        &MachineInstruction::MintWrapped { message },
        vec![
            AccountMeta::new(config_pda, false),
            AccountMeta::new(nonce_pda, false),
            AccountMeta::new(env.wrapped_mint, false),
            AccountMeta::new(destination, false),
            AccountMeta::new_readonly(authority_pda, false),
            AccountMeta::new(env.context.payer.pubkey(), true),
            AccountMeta::new_readonly(spl_token::id(), false),
            AccountMeta::new_readonly(solana_sdk::system_program::id(), false),
            AccountMeta::new_readonly(solana_sdk::sysvar::instructions::id(), false),
            AccountMeta::new(receipt_pda, false),
        ],
    );
    let tx = Transaction::new_signed_with_payer(
        &[ed25519_ix, ix],
        Some(&env.context.payer.pubkey()),
        &[&env.context.payer],
        blockhash,
    );
    env.context.banks_client.process_transaction(tx).await
}

#[tokio::test]
async fn mint_to_wrong_owner_account_fails_and_nonce_survives() {
    // The relayer supplies the destination token account. If it is not
    // owned by the message recipient, the mint must fail on-chain —
    // and the failure must not consume the nonce, so the crossing can
    // be retried with the correct account.
    let mut env = setup(100_000, 500_000).await;
    let blockhash = env.context.banks_client.get_latest_blockhash().await.unwrap();
    let payer = env.context.payer.insecure_clone();
    let stranger = Keypair::new();
    let wrong_account = create_token_account(
        &mut env.context.banks_client,
        &payer,
        &blockhash,
        &env.wrapped_mint,
        &stranger.pubkey(),
    )
    .await;
    let msg = test_message(1, 50_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    let result = send_mint_to(&mut env, msg.clone(), sigs.clone(), wrong_account).await;
    assert_custom_error(result, BridgeError::Unauthorized);
    // Retry with the correct destination account: succeeds.
    send_mint(&mut env, msg, sigs).await.unwrap();
    assert_eq!(
        token_balance(&mut env.context.banks_client, &env.recipient_token_account).await,
        50_000
    );
}

#[tokio::test]
async fn mint_to_wrong_mint_account_fails() {
    // Destination account owned by the recipient but for a different
    // mint: also rejected on-chain.
    let mut env = setup(100_000, 500_000).await;
    let blockhash = env.context.banks_client.get_latest_blockhash().await.unwrap();
    let payer = env.context.payer.insecure_clone();
    let other_mint = create_mint(
        &mut env.context.banks_client,
        &payer,
        &blockhash,
        &payer.pubkey(),
        None,
        6,
    )
    .await;
    let wrong_account = create_token_account(
        &mut env.context.banks_client,
        &payer,
        &blockhash,
        &other_mint,
        &env.recipient.pubkey(),
    )
    .await;
    let msg = test_message(1, 50_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    let result = send_mint_to(&mut env, msg, sigs, wrong_account).await;
    assert_custom_error(result, BridgeError::InvalidAccountData);
}

#[tokio::test]
async fn compute_units_burn() {
    // Measurement test: prints compute units for a Burn, for the
    // record in bridge/VERIFY.md.
    let mut env = setup(100_000, 500_000).await;
    let msg = test_message(1, 50_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    send_mint(&mut env, msg, sigs).await.unwrap();
    let program_id = program_id();
    let (config_pda, _) = config_pda(&program_id);
    let (record_pda, _) = nonce_pda(&program_id, DIR_MACHINE_TO_SOLANA, 1);
    let blockhash = env.context.banks_client.get_latest_blockhash().await.unwrap();
    let burn_ix = Instruction::new_with_borsh(
        program_id,
        &MachineInstruction::Burn {
            amount: 10_000,
            destination: Pubkey::new_unique(),
            nonce: 1,
        },
        vec![
            AccountMeta::new(config_pda, false),
            AccountMeta::new(env.recipient_token_account, false),
            AccountMeta::new(env.wrapped_mint, false),
            AccountMeta::new(record_pda, false),
            AccountMeta::new_readonly(env.recipient.pubkey(), true),
            AccountMeta::new(env.context.payer.pubkey(), true),
            AccountMeta::new_readonly(spl_token::id(), false),
            AccountMeta::new_readonly(solana_sdk::system_program::id(), false),
        ],
    );
    let tx = Transaction::new_signed_with_payer(
        &[burn_ix],
        Some(&env.context.payer.pubkey()),
        &[&env.context.payer, &env.recipient],
        blockhash,
    );
    let result = env
        .context
        .banks_client
        .process_transaction_with_metadata(tx)
        .await
        .unwrap();
    result.result.unwrap();
    let cu = result.metadata.unwrap().compute_units_consumed;
    println!("CU Burn: {cu}");
    assert!(cu < 200_000, "Burn CU unexpectedly high: {cu}");
}

fn sign_hash(hash: &[u8; 32], keys: &[Keypair], n: usize) -> Vec<RelayerSignature> {
    keys.iter()
        .take(n)
        .map(|k| {
            let sig = k.sign_message(hash);
            let mut bytes = [0u8; 64];
            bytes.copy_from_slice(sig.as_ref());
            RelayerSignature {
                relayer: k.pubkey(),
                signature: bytes,
            }
        })
        .collect()
}

async fn send_mint_with_precompile_hash(
    env: &mut Env,
    message: BridgeMessage,
    signatures: Vec<RelayerSignature>,
    precompile_hash: &[u8; 32],
) -> Result<(), solana_program_test::BanksClientError> {
    // Like send_mint, but the ed25519 precompile instruction carries
    // `precompile_hash` as its message instead of the real message
    // hash — the shape of an attestation for a *different* message.
    let program_id = program_id();
    let (config_pda, _) = config_pda(&program_id);
    let (nonce_pda, _) = nonce_pda(&program_id, DIR_SOLANA_TO_MACHINE, message.nonce);
    let (receipt_pda, _) = receipt_pda(&program_id, DIR_SOLANA_TO_MACHINE, message.nonce);
    let (authority_pda, _) = authority_pda(&program_id);
    let blockhash = env.context.banks_client.get_latest_blockhash().await.unwrap();
    let ed25519_ix = build_ed25519_instruction(precompile_hash, &signatures);
    let ix = Instruction::new_with_borsh(
        program_id,
        &MachineInstruction::MintWrapped { message },
        vec![
            AccountMeta::new(config_pda, false),
            AccountMeta::new(nonce_pda, false),
            AccountMeta::new(env.wrapped_mint, false),
            AccountMeta::new(env.recipient_token_account, false),
            AccountMeta::new_readonly(authority_pda, false),
            AccountMeta::new(env.context.payer.pubkey(), true),
            AccountMeta::new_readonly(spl_token::id(), false),
            AccountMeta::new_readonly(solana_sdk::system_program::id(), false),
            AccountMeta::new_readonly(solana_sdk::sysvar::instructions::id(), false),
            AccountMeta::new(receipt_pda, false),
        ],
    );
    let tx = Transaction::new_signed_with_payer(
        &[ed25519_ix, ix],
        Some(&env.context.payer.pubkey()),
        &[&env.context.payer],
        blockhash,
    );
    env.context.banks_client.process_transaction(tx).await
}

#[tokio::test]
async fn attestation_with_wrong_domain_separator_fails() {
    // A quorum of valid signatures over a hash built with the wrong
    // domain separator attests some other message, not this one:
    // the program finds no precompile entries over the real hash.
    let mut env = setup(100_000, 500_000).await;
    let msg = test_message(1, 50_000, env.recipient.pubkey(), env.wrapped_mint);
    let wrong_hash = solana_sdk::hash::hashv(&[b"WRONG-DOMAIN", &msg.canonical_bytes()]).to_bytes();
    let sigs = sign_hash(&wrong_hash, &env.relayers, 3);
    let result = send_mint_with_precompile_hash(&mut env, msg, sigs, &wrong_hash).await;
    assert_custom_error(result, BridgeError::MissingAttestation);
}

#[tokio::test]
async fn relayer_rotation_requires_admin_multisig_and_takes_effect() {
    // Rotation path (BRIDGE.md section 4.3): the relayer set can be
    // replaced, but only by the admin multisig — never by relayers
    // themselves, never by a single admin — and the new set is the
    // only one that counts from that moment on.
    let mut env = setup(100_000, 500_000).await;
    let program_id = program_id();
    let (config_pda, _) = config_pda(&program_id);
    let new_relayers: [Keypair; 5] = std::array::from_fn(|_| Keypair::new());
    let new_pubkeys = relayer_pubkeys(&new_relayers);

    fn set_relayers_ix(
        program_id: Pubkey,
        config: Pubkey,
        admin_pubs: &[Pubkey],
        relayers: [Pubkey; 5],
    ) -> Instruction {
        let mut metas = vec![AccountMeta::new(config, false)];
        for p in admin_pubs {
            metas.push(AccountMeta::new_readonly(*p, true));
        }
        Instruction::new_with_borsh(
            program_id,
            &MachineInstruction::SetRelayers { relayers },
            metas,
        )
    }
    async fn send_admin_ix(
        env: &mut Env,
        ix: Instruction,
        admin_idx: &[usize],
    ) -> Result<(), solana_program_test::BanksClientError> {
        let blockhash = env
            .context
            .banks_client
            .get_latest_blockhash()
            .await
            .unwrap();
        let mut all: Vec<&Keypair> = vec![&env.context.payer];
        for &i in admin_idx {
            all.push(&env.admins[i]);
        }
        let tx = Transaction::new_signed_with_payer(
            &[ix],
            Some(&env.context.payer.pubkey()),
            &all,
            blockhash,
        );
        env.context.banks_client.process_transaction(tx).await
    }
    let admin_pubs: Vec<Pubkey> = env.admins.iter().map(|k| k.pubkey()).collect();

    // One admin is below the 2-of-3 threshold.
    let ix = set_relayers_ix(program_id, config_pda, &admin_pubs[..1], new_pubkeys);
    let result = send_admin_ix(&mut env, ix, &[0]).await;
    assert_custom_error(result, BridgeError::Unauthorized);

    // Two admins, but the proposed set repeats a key.
    let mut dup = new_pubkeys;
    dup[4] = dup[0];
    let ix = set_relayers_ix(program_id, config_pda, &admin_pubs[..2], dup);
    let result = send_admin_ix(&mut env, ix, &[0, 1]).await;
    assert_custom_error(result, BridgeError::DuplicateRelayerSignature);

    // Two admins and a clean set: rotation succeeds.
    let ix = set_relayers_ix(program_id, config_pda, &admin_pubs[..2], new_pubkeys);
    send_admin_ix(&mut env, ix, &[0, 1]).await.unwrap();

    // The old set's attestations no longer count.
    let msg = test_message(1, 50_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    let result = send_mint(&mut env, msg.clone(), sigs).await;
    assert_custom_error(result, BridgeError::UnknownRelayer);

    // The new set's attestations mint.
    let sigs = sign_attestation(&msg, &new_relayers, 3);
    send_mint(&mut env, msg, sigs).await.unwrap();
    assert_eq!(
        token_balance(&mut env.context.banks_client, &env.recipient_token_account).await,
        50_000
    );
}

#[tokio::test]
async fn set_cap_requires_admin_multisig_validates_and_takes_effect() {
    // Cap changes are configuration, and configuration is code
    // (Marlow post-mortem, Nov 2026: a threshold set wrong in an
    // upgrade script drained the bridge). SetCap had no test on
    // either side. Pins: only the 2-of-3 admin multisig can change
    // caps (one admin cannot, relayers cannot), degenerate values
    // are rejected (zero per-tx, zero daily, daily below per-tx),
    // failed attempts leave the caps untouched, and a valid change
    // binds the very next mint on both caps.
    let mut env = setup(100_000, 500_000).await;
    let program_id = program_id();
    let (config_pda, _) = config_pda(&program_id);

    fn set_cap_ix(
        program_id: Pubkey,
        config: Pubkey,
        signer_pubs: &[Pubkey],
        per_tx_cap: u64,
        daily_cap: u64,
    ) -> Instruction {
        let mut metas = vec![AccountMeta::new(config, false)];
        for p in signer_pubs {
            metas.push(AccountMeta::new_readonly(*p, true));
        }
        Instruction::new_with_borsh(
            program_id,
            &MachineInstruction::SetCap {
                per_tx_cap,
                daily_cap,
            },
            metas,
        )
    }
    async fn send_signed(
        env: &mut Env,
        ix: Instruction,
        admin_idx: &[usize],
        relayer_idx: &[usize],
    ) -> Result<(), solana_program_test::BanksClientError> {
        let blockhash = env
            .context
            .banks_client
            .get_latest_blockhash()
            .await
            .unwrap();
        let mut all: Vec<&Keypair> = vec![&env.context.payer];
        for &i in admin_idx {
            all.push(&env.admins[i]);
        }
        for &i in relayer_idx {
            all.push(&env.relayers[i]);
        }
        let tx = Transaction::new_signed_with_payer(
            &[ix],
            Some(&env.context.payer.pubkey()),
            &all,
            blockhash,
        );
        env.context.banks_client.process_transaction(tx).await
    }
    let admin_pubs: Vec<Pubkey> = env.admins.iter().map(|k| k.pubkey()).collect();
    let relayer_pubs: Vec<Pubkey> = env.relayers.iter().map(|k| k.pubkey()).collect();

    // One admin is below the 2-of-3 threshold.
    let ix = set_cap_ix(program_id, config_pda, &admin_pubs[..1], 40_000, 200_000);
    let result = send_signed(&mut env, ix, &[0], &[]).await;
    assert_custom_error(result, BridgeError::Unauthorized);

    // Relayers operate the bridge; they do not govern its caps.
    let ix = set_cap_ix(program_id, config_pda, &relayer_pubs[..2], 40_000, 200_000);
    let result = send_signed(&mut env, ix, &[], &[0, 1]).await;
    assert_custom_error(result, BridgeError::Unauthorized);

    // Degenerate values are rejected even with a full admin quorum:
    // a zero per-tx cap, a zero daily cap, and a daily cap below the
    // per-tx cap (a configuration no mint could ever satisfy sanely).
    for (per_tx, daily) in [(0, 200_000), (40_000, 0), (60_000, 50_000)] {
        let ix = set_cap_ix(program_id, config_pda, &admin_pubs[..2], per_tx, daily);
        let result = send_signed(&mut env, ix, &[0, 1], &[]).await;
        assert_custom_error(result, BridgeError::InvalidAmount);
    }

    // None of the failed attempts moved the caps: the original
    // 100,000 per-tx cap still admits a 100,000 mint.
    let msg = test_message(1, 100_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    send_mint(&mut env, msg, sigs).await.unwrap();

    // A valid 2-of-3 change takes effect immediately.
    let ix = set_cap_ix(program_id, config_pda, &admin_pubs[..2], 40_000, 200_000);
    send_signed(&mut env, ix, &[0, 1], &[])
        .await
        .unwrap();

    // The new per-tx cap binds the next mint...
    let msg = test_message(2, 50_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    let result = send_mint(&mut env, msg, sigs).await;
    assert_custom_error(result, BridgeError::AmountExceedsPerTxCap);

    // ...a mint at the new cap succeeds (the failed attempt did not
    // consume the nonce)...
    let msg = test_message(2, 40_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    send_mint(&mut env, msg, sigs).await.unwrap();

    // ...and the new daily cap binds too: 100,000 + 40,000 + 40,000
    // is inside 200,000, one more 40,000 mint is not.
    let msg = test_message(3, 40_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    send_mint(&mut env, msg, sigs).await.unwrap();
    let msg = test_message(4, 40_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    let result = send_mint(&mut env, msg, sigs).await;
    assert_custom_error(result, BridgeError::AmountExceedsDailyCap);
    assert_eq!(
        token_balance(&mut env.context.banks_client, &env.recipient_token_account).await,
        180_000
    );
}

#[tokio::test]
async fn rotation_while_paused_takes_effect_without_unpausing() {
    // The full incident-response sequence on the mint side (added
    // 2026-11-27, daily build): pause first, rotate the compromised
    // set out while paused, and the bridge must stay paused until a
    // separate admin unpause — rotation must neither be blocked by
    // the pause (or a compromised set could never be removed during
    // an incident) nor silently end it. The lock side pinned this
    // sequence on 2026-11-26; the mint side had pause and rotation
    // tested only separately, and the mint side is the side a forged
    // message drains through (Cyber, 21 Nov 2026: forged messages
    // minted 5,213,000 unbacked CYBER on Solana; Cyber reopened on
    // 27 Nov only after moving to four-validator signatures and
    // 3/5 multisig control). After the sequence completes the old
    // set must stay dead, not just immediately after rotation.
    let mut env = setup(100_000, 500_000).await;
    let program_id = program_id();
    let (config_pda, _) = config_pda(&program_id);
    let new_relayers: [Keypair; 5] = std::array::from_fn(|_| Keypair::new());
    let new_pubkeys = relayer_pubkeys(&new_relayers);

    async fn send_ix(
        env: &mut Env,
        ix: Instruction,
        signer_idx: &[usize],
        relayers_sign: bool,
    ) -> Result<(), solana_program_test::BanksClientError> {
        let blockhash = env
            .context
            .banks_client
            .get_latest_blockhash()
            .await
            .unwrap();
        let mut all: Vec<&Keypair> = vec![&env.context.payer];
        for &i in signer_idx {
            all.push(if relayers_sign {
                &env.relayers[i]
            } else {
                &env.admins[i]
            });
        }
        let tx = Transaction::new_signed_with_payer(
            &[ix],
            Some(&env.context.payer.pubkey()),
            &all,
            blockhash,
        );
        env.context.banks_client.process_transaction(tx).await
    }
    fn admin_ix(
        program_id: Pubkey,
        config: Pubkey,
        signer_pubs: &[Pubkey],
        data: &MachineInstruction,
    ) -> Instruction {
        let mut metas = vec![AccountMeta::new(config, false)];
        for p in signer_pubs {
            metas.push(AccountMeta::new_readonly(*p, true));
        }
        Instruction::new_with_borsh(program_id, data, metas)
    }
    let admin_pubs: Vec<Pubkey> = env.admins.iter().map(|k| k.pubkey()).collect();
    let relayer_pubs: Vec<Pubkey> = env.relayers.iter().map(|k| k.pubkey()).collect();

    // Pause with 2 of the (still current) relayers.
    let ix = admin_ix(
        program_id,
        config_pda,
        &relayer_pubs[..2],
        &MachineInstruction::Pause,
    );
    send_ix(&mut env, ix, &[0, 1], true).await.unwrap();

    // Rotation succeeds while paused: 2-of-3 admins replace the set.
    let ix = admin_ix(
        program_id,
        config_pda,
        &admin_pubs[..2],
        &MachineInstruction::SetRelayers {
            relayers: new_pubkeys,
        },
    );
    send_ix(&mut env, ix, &[0, 1], false).await.unwrap();

    // Rotation did not unpause: even the new set's quorum is
    // refused while paused, and nothing is minted.
    let msg = test_message(1, 50_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs = sign_attestation(&msg, &new_relayers, 3);
    let result = send_mint(&mut env, msg.clone(), sigs).await;
    assert_custom_error(result, BridgeError::BridgePaused);
    assert_eq!(
        token_balance(&mut env.context.banks_client, &env.recipient_token_account).await,
        0
    );

    // Separate admin unpause.
    let ix = admin_ix(
        program_id,
        config_pda,
        &admin_pubs[..2],
        &MachineInstruction::Unpause,
    );
    send_ix(&mut env, ix, &[0, 1], false).await.unwrap();

    // The old set is still dead after the full sequence.
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    let result = send_mint(&mut env, msg.clone(), sigs).await;
    assert_custom_error(result, BridgeError::UnknownRelayer);
    assert_eq!(
        token_balance(&mut env.context.banks_client, &env.recipient_token_account).await,
        0
    );

    // The new set mints.
    let sigs = sign_attestation(&msg, &new_relayers, 3);
    send_mint(&mut env, msg, sigs).await.unwrap();
    assert_eq!(
        token_balance(&mut env.context.banks_client, &env.recipient_token_account).await,
        50_000
    );
}

#[tokio::test]
async fn mint_writes_a_crossing_receipt() {
    // Every completed crossing leaves a permanent receipt PDA,
    // derived from (direction, nonce) so anyone can find and verify
    // it: if this account exists with these fields, this exact
    // message was minted, for this recipient, at this slot.
    let mut env = setup(100_000, 500_000).await;
    let msg = test_message(1, 50_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    send_mint(&mut env, msg.clone(), sigs).await.unwrap();

    let (receipt_addr, _) = receipt_pda(&program_id(), DIR_SOLANA_TO_MACHINE, 1);
    let acc = env
        .context
        .banks_client
        .get_account(receipt_addr)
        .await
        .unwrap()
        .expect("receipt PDA must exist after a successful mint");
    assert_eq!(acc.data.len(), CrossingReceipt::LEN);
    let receipt = CrossingReceipt::try_from_slice(&acc.data).unwrap();
    assert_eq!(receipt.discriminator, DISCRIMINATOR_RECEIPT);
    assert_eq!(receipt.direction, DIR_SOLANA_TO_MACHINE);
    assert_eq!(receipt.nonce, 1);
    assert_eq!(receipt.message_hash, msg.hash());
    assert_eq!(receipt.source_tx, msg.source_tx);
    assert_eq!(receipt.amount, 50_000);
    assert_eq!(receipt.recipient, env.recipient.pubkey());
    assert!(receipt.slot > 0);
}

#[tokio::test]
async fn attestation_with_wrong_message_length_fails() {
    // Same for signatures over a hash of a truncated canonical
    // encoding (100 of 203 bytes): not an attestation for this
    // message.
    let mut env = setup(100_000, 500_000).await;
    let msg = test_message(1, 50_000, env.recipient.pubkey(), env.wrapped_mint);
    let canonical = msg.canonical_bytes();
    let wrong_hash =
        solana_sdk::hash::hashv(&[DOMAIN_SEPARATOR, &canonical[..100]]).to_bytes();
    let sigs = sign_hash(&wrong_hash, &env.relayers, 3);
    let result = send_mint_with_precompile_hash(&mut env, msg, sigs, &wrong_hash).await;
    assert_custom_error(result, BridgeError::MissingAttestation);
}

// ---------------------------------------------------------------------------
// Self-audit regression tests (2026-11-16, REVIEW-1)
//
// F-1: Initialize is bound to the program's upgrade authority, and
// the wrapped mint is validated as a real mint account.
// F-2: pre-funded PDAs are adopted, not permanent blocks.
// F-3: Initialize applies SetRelayers' member-set validation.
// K-1: the token program is pinned explicitly in the handlers.
// ---------------------------------------------------------------------------

/// A started context with the programdata account seeded for a
/// deployer and a wrapped mint created (authority = the bridge
/// authority PDA) — but NOT initialized, so a test can drive
/// Initialize itself.
struct InitFixture {
    context: solana_program_test::ProgramTestContext,
    deployer: Keypair,
    wrapped_mint: Pubkey,
    recipient_token_account: Pubkey,
}

async fn init_fixture() -> InitFixture {
    let program_id = program_id();
    let deployer = Keypair::new();
    let mut program_test = ProgramTest::new(
        "machine_bridge",
        program_id,
        solana_program_test::processor!(processor::process),
    );
    program_test.add_builtin_program("spl_token", spl_token::id(), spl_token_builtin);
    seed_programdata(&mut program_test, &deployer.pubkey());
    let mut context = program_test.start_with_context().await;
    let recent_blockhash = context.last_blockhash;
    let fund_tx = Transaction::new_signed_with_payer(
        &[system_instruction::transfer(
            &context.payer.pubkey(),
            &deployer.pubkey(),
            1_000_000_000,
        )],
        Some(&context.payer.pubkey()),
        &[&context.payer],
        recent_blockhash,
    );
    context.banks_client.process_transaction(fund_tx).await.unwrap();
    let recipient = Keypair::new();
    let (authority_pda, _) = authority_pda(&program_id);
    let wrapped_mint = create_mint(
        &mut context.banks_client,
        &context.payer,
        &recent_blockhash,
        &authority_pda,
        Some(&authority_pda),
        6,
    )
    .await;
    let recipient_token_account = create_token_account(
        &mut context.banks_client,
        &context.payer,
        &recent_blockhash,
        &wrapped_mint,
        &recipient.pubkey(),
    )
    .await;
    InitFixture {
        context,
        deployer,
        wrapped_mint,
        recipient_token_account,
    }
}

async fn send_init_as(
    fx: &mut InitFixture,
    payer: &Keypair,
    relayers: [Pubkey; 5],
    admins: [Pubkey; 3],
    wrapped_mint: Pubkey,
) -> Result<(), solana_program_test::BanksClientError> {
    let ix = initialize_ix(&payer.pubkey(), relayers, admins, wrapped_mint, wrapped_mint, 100_000, 500_000);
    let blockhash = fx.context.banks_client.get_latest_blockhash().await.unwrap();
    let tx = Transaction::new_signed_with_payer(
        &[ix],
        Some(&fx.context.payer.pubkey()),
        &[&fx.context.payer, payer],
        blockhash,
    );
    fx.context.banks_client.process_transaction(tx).await
}

#[tokio::test]
async fn stranger_cannot_initialize_but_upgrade_authority_can() {
    // Self-audit F-1: before the fix, the first caller after
    // deployment — anyone — set the relayers, admins, and caps.
    let mut fx = init_fixture().await;
    let wrapped = fx.wrapped_mint;
    let relayers = relayer_keypairs();
    let admins = admin_keypairs();
    let stranger = Keypair::new();
    let blockhash = fx.context.banks_client.get_latest_blockhash().await.unwrap();
    let fund_tx = Transaction::new_signed_with_payer(
        &[system_instruction::transfer(
            &fx.context.payer.pubkey(),
            &stranger.pubkey(),
            1_000_000_000,
        )],
        Some(&fx.context.payer.pubkey()),
        &[&fx.context.payer],
        blockhash,
    );
    fx.context.banks_client.process_transaction(fund_tx).await.unwrap();

    let result = send_init_as(
        &mut fx,
        &stranger,
        relayer_pubkeys(&relayers),
        admin_pubkeys(&admins),
        wrapped,
    )
    .await;
    assert_custom_error(result, BridgeError::Unauthorized);

    // The upgrade authority's Initialize goes through and stores
    // exactly its sets and mint.
    let deployer = Keypair::try_from(fx.deployer.to_bytes().as_slice()).unwrap();
    // (deployer is moved out of the fixture via a byte copy because
    // send_init_as borrows the fixture mutably.)
    let result = send_init_as(
        &mut fx,
        &deployer,
        relayer_pubkeys(&relayers),
        admin_pubkeys(&admins),
        wrapped,
    )
    .await;
    result.unwrap();
    let (config_pda, _) = config_pda(&program_id());
    let acc: Account = fx
        .context
        .banks_client
        .get_account(config_pda)
        .await
        .unwrap()
        .unwrap();
    let cfg = MachineConfig::try_from_slice(&acc.data).unwrap();
    assert_eq!(cfg.relayers.relayers, relayer_pubkeys(&relayers));
    assert_eq!(cfg.admins.admins, admin_pubkeys(&admins));
    assert_eq!(cfg.wrapped_mint, fx.wrapped_mint);
    // Debate round 2026-11-18 (A-1): Initialize stores the registered
    // source mint (this fixture registers the wrapped mint value).
    assert_eq!(cfg.source_mint, fx.wrapped_mint);
}

#[tokio::test]
async fn initialize_rejects_duplicate_members() {
    // Self-audit F-3.
    let mut fx = init_fixture().await;
    let wrapped = fx.wrapped_mint;
    let deployer = Keypair::try_from(fx.deployer.to_bytes().as_slice()).unwrap();
    let mut dup_relayers = relayer_pubkeys(&relayer_keypairs());
    dup_relayers[1] = dup_relayers[0];
    dup_relayers[2] = dup_relayers[0];
    let result = send_init_as(
        &mut fx,
        &deployer,
        dup_relayers,
        admin_pubkeys(&admin_keypairs()),
        wrapped,
    )
    .await;
    assert_custom_error(result, BridgeError::DuplicateRelayerSignature);

    let mut dup_admins = admin_pubkeys(&admin_keypairs());
    dup_admins[2] = dup_admins[0];
    let result = send_init_as(
        &mut fx,
        &deployer,
        relayer_pubkeys(&relayer_keypairs()),
        dup_admins,
        wrapped,
    )
    .await;
    assert_custom_error(result, BridgeError::DuplicateRelayerSignature);
}

#[tokio::test]
async fn initialize_validates_the_wrapped_mint_account() {
    // Self-audit F-1 (Machine side): the wrapped mint used to be
    // taken from instruction data with no account validation — an
    // initializer could point the bridge at a mint whose authority
    // they personally hold.
    let mut fx = init_fixture().await;
    let deployer = Keypair::try_from(fx.deployer.to_bytes().as_slice()).unwrap();
    let token_account = fx.recipient_token_account;

    // A pubkey with no account at all is not a mint.
    let phantom = Pubkey::new_unique();
    let result = send_init_as(
        &mut fx,
        &deployer,
        relayer_pubkeys(&relayer_keypairs()),
        admin_pubkeys(&admin_keypairs()),
        phantom,
    )
    .await;
    assert_custom_error(result, BridgeError::InvalidAccountData);

    // A token ACCOUNT is not a mint, even though the token program
    // owns it: the mint-state parse must reject it.
    let result = send_init_as(
        &mut fx,
        &deployer,
        relayer_pubkeys(&relayer_keypairs()),
        admin_pubkeys(&admin_keypairs()),
        token_account,
    )
    .await;
    assert!(result.is_err(), "token account passed as mint must fail");
}

#[tokio::test]
async fn mint_succeeds_with_prefunded_nonce_and_receipt_pdas() {
    // Self-audit F-2: pre-funding the destination nonce PDA (and
    // the receipt PDA) used to brick the crossing permanently.
    let mut env = setup(100_000, 500_000).await;
    let program_id = program_id();
    let (nonce_addr, _) = nonce_pda(&program_id, DIR_SOLANA_TO_MACHINE, 1);
    let (receipt_addr, _) = receipt_pda(&program_id, DIR_SOLANA_TO_MACHINE, 1);
    for target in [nonce_addr, receipt_addr] {
        let blockhash = env.context.banks_client.get_latest_blockhash().await.unwrap();
        let grief_tx = Transaction::new_signed_with_payer(
            &[system_instruction::transfer(
                &env.context.payer.pubkey(),
                &target,
                1_000_000,
            )],
            Some(&env.context.payer.pubkey()),
            &[&env.context.payer],
            blockhash,
        );
        env.context.banks_client.process_transaction(grief_tx).await.unwrap();
    }
    let msg = test_message(1, 50_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    send_mint(&mut env, msg, sigs).await.unwrap();
    assert_eq!(
        token_balance(&mut env.context.banks_client, &env.recipient_token_account).await,
        50_000
    );
}

#[tokio::test]
async fn burn_succeeds_with_prefunded_record_pda() {
    // Self-audit F-2, burn-record variant.
    let mut env = setup(100_000, 500_000).await;
    let msg = test_message(1, 50_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    send_mint(&mut env, msg, sigs).await.unwrap();
    let (record_addr, _) = nonce_pda(&program_id(), DIR_MACHINE_TO_SOLANA, 1);
    let blockhash = env.context.banks_client.get_latest_blockhash().await.unwrap();
    let grief_tx = Transaction::new_signed_with_payer(
        &[system_instruction::transfer(
            &env.context.payer.pubkey(),
            &record_addr,
            1_000_000,
        )],
        Some(&env.context.payer.pubkey()),
        &[&env.context.payer],
        blockhash,
    );
    env.context.banks_client.process_transaction(grief_tx).await.unwrap();
    send_burn(&mut env, 1, 20_000).await.unwrap();
    assert_eq!(
        token_balance(&mut env.context.banks_client, &env.recipient_token_account).await,
        30_000
    );
}

#[tokio::test]
async fn mint_with_substitute_token_program_fails() {
    // Self-audit K-1 hardening: the token program is pinned in the
    // handler itself now, not only inside spl-token's CPI builders.
    let mut env = setup(100_000, 500_000).await;
    let program_id = program_id();
    let (config_pda, _) = config_pda(&program_id);
    let (nonce_addr, _) = nonce_pda(&program_id, DIR_SOLANA_TO_MACHINE, 1);
    let (receipt_addr, _) = receipt_pda(&program_id, DIR_SOLANA_TO_MACHINE, 1);
    let (authority_pda, _) = authority_pda(&program_id);
    let msg = test_message(1, 50_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    let blockhash = env.context.banks_client.get_latest_blockhash().await.unwrap();
    let ed25519_ix = build_ed25519_instruction(&msg.hash(), &sigs);
    let ix = Instruction::new_with_borsh(
        program_id,
        &MachineInstruction::MintWrapped { message: msg },
        vec![
            AccountMeta::new(config_pda, false),
            AccountMeta::new(nonce_addr, false),
            AccountMeta::new(env.wrapped_mint, false),
            AccountMeta::new(env.recipient_token_account, false),
            AccountMeta::new_readonly(authority_pda, false),
            AccountMeta::new(env.context.payer.pubkey(), true),
            AccountMeta::new_readonly(Pubkey::new_unique(), false),
            AccountMeta::new_readonly(solana_sdk::system_program::id(), false),
            AccountMeta::new_readonly(solana_sdk::sysvar::instructions::id(), false),
            AccountMeta::new(receipt_addr, false),
        ],
    );
    let tx = Transaction::new_signed_with_payer(
        &[ed25519_ix, ix],
        Some(&env.context.payer.pubkey()),
        &[&env.context.payer],
        blockhash,
    );
    let result = env.context.banks_client.process_transaction(tx).await;
    assert_custom_error(result, BridgeError::InvalidAccountData);
    assert_eq!(
        token_balance(&mut env.context.banks_client, &env.recipient_token_account).await,
        0
    );
}


// ---------------------------------------------------------------------------
// Debate round 2026-11-17 (scope 1): regression tests for the findings
// that survived the two-reviewer debate.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn debate_initialize_rejects_personal_mint_authority() {
    // A1/B3: a wrapped mint whose mint authority is a personal key
    // (not the bridge-authority PDA) must be rejected at Initialize,
    // as must one whose freeze authority is personal even when the
    // mint authority is the PDA.
    let mut fx = init_fixture().await;
    let deployer = Keypair::try_from(fx.deployer.to_bytes().as_slice()).unwrap();
    let (authority_pda, _) = authority_pda(&program_id());
    let personal = Keypair::new();
    let blockhash = fx.context.banks_client.get_latest_blockhash().await.unwrap();
    let payer = fx.context.payer.insecure_clone();

    let personal_mint = create_mint(
        &mut fx.context.banks_client,
        &payer,
        &blockhash,
        &personal.pubkey(),
        None,
        6,
    )
    .await;
    let result = send_init_as(
        &mut fx,
        &deployer,
        relayer_pubkeys(&relayer_keypairs()),
        admin_pubkeys(&admin_keypairs()),
        personal_mint,
    )
    .await;
    assert_custom_error(result, BridgeError::InvalidAccountData);

    let frozen_mint = create_mint(
        &mut fx.context.banks_client,
        &payer,
        &blockhash,
        &authority_pda,
        Some(&personal.pubkey()),
        6,
    )
    .await;
    let result = send_init_as(
        &mut fx,
        &deployer,
        relayer_pubkeys(&relayer_keypairs()),
        admin_pubkeys(&admin_keypairs()),
        frozen_mint,
    )
    .await;
    assert_custom_error(result, BridgeError::InvalidAccountData);
}

#[tokio::test]
async fn debate_mint_to_authority_pda_recipient_fails() {
    // A5 (mirror): minted tokens owned by the authority PDA could
    // never be burned (a PDA cannot sign a Burn), stranding backing.
    let mut env = setup(100_000, 500_000).await;
    let (authority_pda, _) = authority_pda(&program_id());
    let blockhash = env.context.banks_client.get_latest_blockhash().await.unwrap();
    let payer = env.context.payer.insecure_clone();
    let pda_account = create_token_account(
        &mut env.context.banks_client,
        &payer,
        &blockhash,
        &env.wrapped_mint,
        &authority_pda,
    )
    .await;
    let msg = test_message(1, 50_000, authority_pda, env.wrapped_mint);
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    let result = send_mint_to(&mut env, msg, sigs, pda_account).await;
    assert_custom_error(result, BridgeError::InvalidAccountData);
    assert_eq!(
        token_balance(&mut env.context.banks_client, &pda_account).await,
        0
    );
}

#[tokio::test]
async fn debate_burn_with_wrong_mint_account_fails() {
    // A8/B6: Burn must pin the mint account to config.wrapped_mint in
    // the handler, not rely on the token program's CPI check.
    let mut env = setup(100_000, 500_000).await;
    let msg = test_message(1, 50_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    send_mint(&mut env, msg, sigs).await.unwrap();
    let blockhash = env.context.banks_client.get_latest_blockhash().await.unwrap();
    let payer = env.context.payer.insecure_clone();
    let other_mint = create_mint(
        &mut env.context.banks_client,
        &payer,
        &blockhash,
        &payer.pubkey(),
        None,
        6,
    )
    .await;
    let program_id = program_id();
    let (config_pda, _) = config_pda(&program_id);
    let (record_pda, _) = nonce_pda(&program_id, DIR_MACHINE_TO_SOLANA, 1);
    let blockhash = env.context.banks_client.get_latest_blockhash().await.unwrap();
    let burn_ix = Instruction::new_with_borsh(
        program_id,
        &MachineInstruction::Burn {
            amount: 10_000,
            destination: Pubkey::new_unique(),
            nonce: 1,
        },
        vec![
            AccountMeta::new(config_pda, false),
            AccountMeta::new(env.recipient_token_account, false),
            AccountMeta::new(other_mint, false),
            AccountMeta::new(record_pda, false),
            AccountMeta::new_readonly(env.recipient.pubkey(), true),
            AccountMeta::new(env.context.payer.pubkey(), true),
            AccountMeta::new_readonly(spl_token::id(), false),
            AccountMeta::new_readonly(solana_sdk::system_program::id(), false),
        ],
    );
    let tx = Transaction::new_signed_with_payer(
        &[burn_ix],
        Some(&env.context.payer.pubkey()),
        &[&env.context.payer, &env.recipient],
        blockhash,
    );
    let result = env.context.banks_client.process_transaction(tx).await;
    assert_custom_error(result, BridgeError::InvalidAccountData);
    assert_eq!(
        token_balance(&mut env.context.banks_client, &env.recipient_token_account).await,
        50_000
    );
}

#[tokio::test]
async fn debate_pause_with_non_pda_config_fails() {
    // A6/B5: admin handlers must re-derive the config PDA, not trust
    // any program-owned account that parses as a config. Seed a fake
    // config (valid bytes, attacker's admins) at a non-PDA address;
    // a Pause signed by the fake config's admins must fail.
    let program_id = program_id();
    let admins = admin_keypairs();
    let fake_config = MachineConfig::new(
        relayer_pubkeys(&relayer_keypairs()),
        admin_pubkeys(&admins),
        Pubkey::new_unique(),
        Pubkey::new_unique(),
        100_000,
        500_000,
        255,
    );
    let fake_addr = Pubkey::new_unique();
    let mut data = vec![0u8; MachineConfig::LEN];
    borsh::to_writer(&mut data[..], &fake_config).unwrap();
    let deployer = Keypair::new();
    let mut program_test = ProgramTest::new(
        "machine_bridge",
        program_id,
        solana_program_test::processor!(processor::process),
    );
    program_test.add_builtin_program("spl_token", spl_token::id(), spl_token_builtin);
    seed_programdata(&mut program_test, &deployer.pubkey());
    program_test.add_account(
        fake_addr,
        Account {
            lamports: 10_000_000,
            data,
            owner: program_id,
            executable: false,
            rent_epoch: 0,
        },
    );
    let mut context = program_test.start_with_context().await;
    let blockhash = context.banks_client.get_latest_blockhash().await.unwrap();
    let pause_ix = Instruction::new_with_borsh(
        program_id,
        &MachineInstruction::Pause,
        vec![
            AccountMeta::new(fake_addr, false),
            AccountMeta::new_readonly(admins[0].pubkey(), true),
            AccountMeta::new_readonly(admins[1].pubkey(), true),
        ],
    );
    let tx = Transaction::new_signed_with_payer(
        &[pause_ix],
        Some(&context.payer.pubkey()),
        &[&context.payer, &admins[0], &admins[1]],
        blockhash,
    );
    let result = context.banks_client.process_transaction(tx).await;
    assert_custom_error(result, BridgeError::InvalidAccountData);
}

#[tokio::test]
async fn debate_mint_with_wrong_source_mint_fails() {
    // Debate round 2026-11-18 (A-1/B-F1): a quorum attestation naming
    // a different source mint than the deployment's registered
    // source_mint must be rejected. Pre-fix there was no source-mint
    // binding on the mint path at all, and this minted.
    let mut env = setup(100_000, 500_000).await;
    let msg = test_message(1, 50_000, env.recipient.pubkey(), Pubkey::new_unique());
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    let result = send_mint(&mut env, msg, sigs).await;
    assert_custom_error(result, BridgeError::InvalidAccountData);
}

// ---------------------------------------------------------------------------
// Debate round 2026-11-20 (scope 1, rotation 2): regression tests.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn debate_r2_initialize_rejects_pre_minted_supply() {
    // B-F1: a wrapped mint pre-minted by the initializer before the
    // mint authority is handed to the bridge PDA must be rejected;
    // config.total_outstanding starts at 0, so any existing supply
    // is unbacked and redeemable against honest deposits.
    let mut fx = init_fixture().await;
    let deployer = Keypair::try_from(fx.deployer.to_bytes().as_slice()).unwrap();
    let (authority_pda, _) = authority_pda(&program_id());
    let personal = Keypair::new();
    let payer = fx.context.payer.insecure_clone();
    let blockhash = fx.context.banks_client.get_latest_blockhash().await.unwrap();
    let mint = create_mint(
        &mut fx.context.banks_client,
        &payer,
        &blockhash,
        &personal.pubkey(),
        None,
        6,
    )
    .await;
    let personal_account = create_token_account(
        &mut fx.context.banks_client,
        &payer,
        &blockhash,
        &mint,
        &personal.pubkey(),
    )
    .await;
    let blockhash = fx.context.banks_client.get_latest_blockhash().await.unwrap();
    let mint_ix = spl_token::instruction::mint_to(
        &spl_token::id(),
        &mint,
        &personal_account,
        &personal.pubkey(),
        &[],
        1_000_000,
    )
    .unwrap();
    let tx = Transaction::new_signed_with_payer(
        &[mint_ix],
        Some(&payer.pubkey()),
        &[&payer, &personal],
        blockhash,
    );
    fx.context.banks_client.process_transaction(tx).await.unwrap();
    let blockhash = fx.context.banks_client.get_latest_blockhash().await.unwrap();
    let set_ix = spl_token::instruction::set_authority(
        &spl_token::id(),
        &mint,
        Some(&authority_pda),
        spl_token::instruction::AuthorityType::MintTokens,
        &personal.pubkey(),
        &[],
    )
    .unwrap();
    let tx = Transaction::new_signed_with_payer(
        &[set_ix],
        Some(&payer.pubkey()),
        &[&payer, &personal],
        blockhash,
    );
    fx.context.banks_client.process_transaction(tx).await.unwrap();
    let result = send_init_as(
        &mut fx,
        &deployer,
        relayer_pubkeys(&relayer_keypairs()),
        admin_pubkeys(&admin_keypairs()),
        mint,
    )
    .await;
    assert_custom_error(result, BridgeError::InvalidAccountData);
}

#[tokio::test]
async fn debate_r2_initialize_rejects_default_source_mint() {
    // A-F2 (partial, as debated): a default source_mint can never be
    // carried by an honest message; storing it bricks MintWrapped
    // permanently because Initialize is one-shot.
    let mut fx = init_fixture().await;
    let wrapped = fx.wrapped_mint;
    let ix = initialize_ix(
        &fx.deployer.pubkey(),
        relayer_pubkeys(&relayer_keypairs()),
        admin_pubkeys(&admin_keypairs()),
        wrapped,
        Pubkey::default(),
        100_000,
        500_000,
    );
    let blockhash = fx.context.banks_client.get_latest_blockhash().await.unwrap();
    let tx = Transaction::new_signed_with_payer(
        &[ix],
        Some(&fx.context.payer.pubkey()),
        &[&fx.context.payer, &fx.deployer],
        blockhash,
    );
    let result = fx.context.banks_client.process_transaction(tx).await;
    assert_custom_error(result, BridgeError::InvalidAccountData);
}

#[tokio::test]
async fn debate_r2_burn_to_default_destination_fails() {
    // B-F4: destination == Pubkey::default() pays a keyless black
    // hole on the Solana side; reject before any tokens burn.
    let mut env = setup(100_000, 500_000).await;
    let msg = test_message(1, 50_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    send_mint(&mut env, msg, sigs).await.unwrap();
    let program_id = program_id();
    let (config_pda, _) = config_pda(&program_id);
    let (record_pda, _) = nonce_pda(&program_id, DIR_MACHINE_TO_SOLANA, 9);
    let blockhash = env.context.banks_client.get_latest_blockhash().await.unwrap();
    let burn_ix = Instruction::new_with_borsh(
        program_id,
        &MachineInstruction::Burn {
            amount: 10_000,
            destination: Pubkey::default(),
            nonce: 9,
        },
        vec![
            AccountMeta::new(config_pda, false),
            AccountMeta::new(env.recipient_token_account, false),
            AccountMeta::new(env.wrapped_mint, false),
            AccountMeta::new(record_pda, false),
            AccountMeta::new_readonly(env.recipient.pubkey(), true),
            AccountMeta::new(env.context.payer.pubkey(), true),
            AccountMeta::new_readonly(spl_token::id(), false),
            AccountMeta::new_readonly(solana_sdk::system_program::id(), false),
        ],
    );
    let tx = Transaction::new_signed_with_payer(
        &[burn_ix],
        Some(&env.context.payer.pubkey()),
        &[&env.context.payer, &env.recipient],
        blockhash,
    );
    let result = env.context.banks_client.process_transaction(tx).await;
    assert_custom_error(result, BridgeError::InvalidAccountData);
    assert_eq!(
        token_balance(&mut env.context.banks_client, &env.recipient_token_account).await,
        50_000
    );
}

#[tokio::test]
async fn unpause_requires_two_admins() {
    // Unpause is the revival path, and BRIDGE.md 4.3 makes it
    // admin-multisig only: verify_admins with the 2-of-3 threshold,
    // no relayer path at all. Existing tests pin that a relayer
    // pair cannot unpause and that 2 admins can — but the threshold
    // edge itself was never attempted: a single admin (one
    // compromised or impatient key reviving the bridge alone, and
    // with it the tightened-cap recovery window on the lock side)
    // must fail, and padding the signer set with a relayer must
    // not help, because pause's dual threshold does not carry over
    // to unpause. Pins: pause by 2 relayers; 1 admin unpause fails
    // (Unauthorized); 1 admin + 1 relayer unpause fails
    // (Unauthorized); the bridge is still paused afterwards (a mint
    // is refused with BridgePaused and its nonce is not consumed);
    // 2 admins unpause and the refused mint succeeds.
    let mut env = setup(100_000, 500_000).await;
    let program_id = program_id();
    let (config_pda, _) = config_pda(&program_id);

    fn pause_ix(
        program_id: Pubkey,
        config: Pubkey,
        signer_pubs: &[Pubkey],
        ix_data: &MachineInstruction,
    ) -> Instruction {
        let mut metas = vec![AccountMeta::new(config, false)];
        for p in signer_pubs {
            metas.push(AccountMeta::new_readonly(*p, true));
        }
        Instruction::new_with_borsh(program_id, ix_data, metas)
    }
    async fn send_signed(
        env: &mut Env,
        ix: Instruction,
        admin_idx: &[usize],
        relayer_idx: &[usize],
    ) -> Result<(), solana_program_test::BanksClientError> {
        let blockhash = env
            .context
            .banks_client
            .get_latest_blockhash()
            .await
            .unwrap();
        let mut all: Vec<&Keypair> = vec![&env.context.payer];
        for &i in admin_idx {
            all.push(&env.admins[i]);
        }
        for &i in relayer_idx {
            all.push(&env.relayers[i]);
        }
        let tx = Transaction::new_signed_with_payer(
            &[ix],
            Some(&env.context.payer.pubkey()),
            &all,
            blockhash,
        );
        env.context.banks_client.process_transaction(tx).await
    }
    let admin_pubs: Vec<Pubkey> = env.admins.iter().map(|k| k.pubkey()).collect();
    let relayer_pubs: Vec<Pubkey> = env.relayers.iter().map(|k| k.pubkey()).collect();

    // Pause with 2 relayers — the fast emergency path.
    let ix = pause_ix(
        program_id,
        config_pda,
        &relayer_pubs[..2],
        &MachineInstruction::Pause,
    );
    send_signed(&mut env, ix, &[], &[0, 1]).await.unwrap();

    // One admin is below the 2-of-3 unpause threshold.
    let ix = pause_ix(
        program_id,
        config_pda,
        &admin_pubs[..1],
        &MachineInstruction::Unpause,
    );
    let result = send_signed(&mut env, ix, &[0], &[]).await;
    assert_custom_error(result, BridgeError::Unauthorized);

    // One admin plus one relayer still fails: unpause counts
    // admins only, so a relayer signature adds nothing here even
    // though the same pair could have paused.
    let mut mixed_pubs = admin_pubs[..1].to_vec();
    mixed_pubs.push(relayer_pubs[0]);
    let ix = pause_ix(
        program_id,
        config_pda,
        &mixed_pubs,
        &MachineInstruction::Unpause,
    );
    let result = send_signed(&mut env, ix, &[0], &[0]).await;
    assert_custom_error(result, BridgeError::Unauthorized);

    // Both failed attempts left the bridge paused: a mint is
    // refused and its nonce is not consumed.
    let msg = test_message(1, 10_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    let result = send_mint(&mut env, msg, sigs).await;
    assert_custom_error(result, BridgeError::BridgePaused);

    // Two admins unpause; the refused mint now succeeds.
    let ix = pause_ix(
        program_id,
        config_pda,
        &admin_pubs[..2],
        &MachineInstruction::Unpause,
    );
    send_signed(&mut env, ix, &[0, 1], &[]).await.unwrap();

    let msg = test_message(1, 10_000, env.recipient.pubkey(), env.wrapped_mint);
    let sigs = sign_attestation(&msg, &env.relayers, 3);
    send_mint(&mut env, msg, sigs).await.unwrap();
    assert_eq!(
        token_balance(&mut env.context.banks_client, &env.recipient_token_account).await,
        10_000
    );
}
