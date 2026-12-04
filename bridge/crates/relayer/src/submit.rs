//! Building the destination-chain instructions for a quorum
//! attestation. Account order is copied exactly from the program
//! processors (and from their integration tests) — a wrong order is
//! a failed transaction, never a wrong mint, because the programs
//! re-check every PDA, the mint, and the destination owner on-chain.

use bridge_common::{
    authority_pda, build_ed25519_instruction, config_pda, nonce_pda, receipt_pda, BridgeMessage,
    CrossingReceipt, LockInstruction, MachineInstruction, RelayerSignature,
    DIR_MACHINE_TO_SOLANA, DIR_SOLANA_TO_MACHINE, DISCRIMINATOR_RECEIPT,
};
use borsh::BorshDeserialize as _;

/// Is the account at the receipt PDA a GENUINE crossing receipt
/// written by the destination program — right owner, parses as a
/// `CrossingReceipt`, right discriminator, direction, and nonce?
/// Existence alone is NOT proof (debate scope-2r2, A-F1): anyone
/// can pre-fund the predictable receipt PDA with an empty
/// system-owned account, and the destination programs deliberately
/// adopt such pristine shells when they write the real receipt —
/// so an existence-only check in the submitter permanently
/// suppresses a crossing that was never processed.
pub fn receipt_is_genuine(
    owner: &Pubkey,
    data: &[u8],
    program_id: &Pubkey,
    direction: u8,
    nonce: u64,
) -> bool {
    if owner != program_id {
        return false;
    }
    let Ok(r) = CrossingReceipt::try_from_slice(data) else {
        return false;
    };
    r.discriminator == DISCRIMINATOR_RECEIPT && r.direction == direction && r.nonce == nonce
}
use solana_program::{
    instruction::{AccountMeta, Instruction},
    pubkey::Pubkey,
    system_program,
    sysvar,
};

/// The submission for one attested message is TWO instructions in one
/// transaction — THREE when the destination account must be created
/// (see below): first the ed25519 precompile instruction carrying the
/// quorum signatures over the message hash (the runtime verifies them
/// before anything executes), then the bridge instruction, which reads
/// the attestation back from the instructions sysvar. The destination
/// programs scan EVERY preceding instruction for the ed25519 one
/// (bridge-common `verify_precompile_attestation`), so an account-
/// creation instruction between the two does not disturb the binding.
///
/// MintWrapped on Machine (machine-bridge processor, in order):
/// config, nonce record, wrapped mint, destination token account,
/// bridge authority, payer, token program, system program,
/// instructions sysvar. `wrapped_mint` comes from the relayer config —
/// the message itself carries the *original* Solana mint, not the
/// wrapped one.
///
/// `create_destination_account` (debate scope-2r4, A-F1; remedy
/// approved 2026-12-03): when the recipient has never held the
/// destination mint, their associated token account does not exist
/// and the destination program's `TokenAccount::unpack` can never
/// succeed — the crossing was stranded forever. When the caller has
/// established that the destination account is missing AND is the
/// recipient's associated token account for the mint (see
/// `plan_destination_account`), the submission carries the ATA
/// program's CreateIdempotent instruction ahead of the bridge
/// instruction, so the account is created inside the same
/// transaction. CreateIdempotent is a no-op when the account already
/// exists, so a race with an out-of-band creation cannot fail the
/// crossing either.
pub fn build_mint_instructions(
    machine_program_id: &Pubkey,
    message: &BridgeMessage,
    signatures: Vec<RelayerSignature>,
    wrapped_mint: &Pubkey,
    destination_token_account: &Pubkey,
    payer: &Pubkey,
    create_destination_account: bool,
) -> Vec<Instruction> {
    let (config, _) = config_pda(machine_program_id);
    let (nonce, _) = nonce_pda(machine_program_id, DIR_SOLANA_TO_MACHINE, message.nonce);
    let (authority, _) = authority_pda(machine_program_id);
    let (receipt, _) = receipt_pda(machine_program_id, DIR_SOLANA_TO_MACHINE, message.nonce);
    let mint_ix = Instruction::new_with_borsh(
        *machine_program_id,
        &MachineInstruction::MintWrapped {
            message: message.clone(),
        },
        vec![
            AccountMeta::new(config, false),
            AccountMeta::new(nonce, false),
            AccountMeta::new(*wrapped_mint, false),
            AccountMeta::new(*destination_token_account, false),
            AccountMeta::new_readonly(authority, false),
            AccountMeta::new(*payer, true),
            AccountMeta::new_readonly(spl_token_id(), false),
            AccountMeta::new_readonly(system_program::id(), false),
            AccountMeta::new_readonly(sysvar::instructions::ID, false),
            AccountMeta::new(receipt, false),
        ],
    );
    assemble_submission(
        message,
        signatures,
        mint_ix,
        create_destination_account.then(|| {
            build_create_destination_account_instruction(
                payer,
                destination_token_account,
                &message.recipient,
                wrapped_mint,
            )
        }),
    )
}

/// Unlock on Solana (solana-lock processor, in order): config, vault,
/// destination token account, nonce record, vault authority, payer,
/// token program, system program, instructions sysvar.
/// `create_destination_account` works exactly as in
/// `build_mint_instructions`, with the *source* mint (the message's
/// own mint — the unlock destination holds the original token).
pub fn build_unlock_instructions(
    lock_program_id: &Pubkey,
    message: &BridgeMessage,
    signatures: Vec<RelayerSignature>,
    vault: &Pubkey,
    destination_token_account: &Pubkey,
    payer: &Pubkey,
    create_destination_account: bool,
) -> Vec<Instruction> {
    let (config, _) = config_pda(lock_program_id);
    let (nonce, _) = nonce_pda(lock_program_id, DIR_MACHINE_TO_SOLANA, message.nonce);
    let (authority, _) = authority_pda(lock_program_id);
    let (receipt, _) = receipt_pda(lock_program_id, DIR_MACHINE_TO_SOLANA, message.nonce);
    let unlock_ix = Instruction::new_with_borsh(
        *lock_program_id,
        &LockInstruction::Unlock {
            message: message.clone(),
        },
        vec![
            AccountMeta::new(config, false),
            AccountMeta::new(*vault, false),
            AccountMeta::new(*destination_token_account, false),
            AccountMeta::new(nonce, false),
            AccountMeta::new_readonly(authority, false),
            AccountMeta::new(*payer, true),
            AccountMeta::new_readonly(spl_token_id(), false),
            AccountMeta::new_readonly(system_program::id(), false),
            AccountMeta::new_readonly(sysvar::instructions::ID, false),
            AccountMeta::new(receipt, false),
        ],
    );
    assemble_submission(
        message,
        signatures,
        unlock_ix,
        create_destination_account.then(|| {
            build_create_destination_account_instruction(
                payer,
                destination_token_account,
                &message.recipient,
                &message.source_mint,
            )
        }),
    )
}

/// Order the submission: ed25519 attestation first, then the
/// optional destination-account creation, then the bridge
/// instruction. The bridge programs verify the attestation by
/// scanning every instruction before theirs, so the creation
/// instruction in the middle is inert to them.
fn assemble_submission(
    message: &BridgeMessage,
    signatures: Vec<RelayerSignature>,
    bridge_ix: Instruction,
    create_ix: Option<Instruction>,
) -> Vec<Instruction> {
    let mut ixs = vec![build_ed25519_instruction(&message.hash(), &signatures)];
    if let Some(create_ix) = create_ix {
        ixs.push(create_ix);
    }
    ixs.push(bridge_ix);
    ixs
}

/// Derive the recipient's associated token account — the
/// deterministic destination for a crossing when the operator did
/// not name an explicit account (debate scope-2r3, B-F2).
pub fn derived_destination_token_account(recipient: &Pubkey, mint: &Pubkey) -> Pubkey {
    Pubkey::find_program_address(
        &[recipient.as_ref(), spl_token_id().as_ref(), mint.as_ref()],
        &associated_token_program_id(),
    )
    .0
}

/// What the submitter may do about the destination token account,
/// decided from whether the account exists (debate scope-2r4,
/// A-F1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DestinationAccountPlan {
    /// The account exists. The caller validates its mint and owner
    /// against the message exactly as before — creation never
    /// applies, and an existing account is never touched.
    Existing,
    /// The account does not exist and IS the recipient's associated
    /// token account for the destination mint: the submission
    /// creates it (CreateIdempotent) in the same transaction.
    CreateAssociated,
    /// The account does not exist and is NOT the recipient's
    /// associated token account. The relayer cannot create an
    /// arbitrary account — it cannot know its type or authority —
    /// so the caller keeps the pre-A-F1 hard error. (An operator
    /// can still create such an account out-of-band, or the
    /// recipient's ATA can be used instead.)
    Missing,
}

/// Decide the destination-account plan. Creation is deliberately
/// narrow: only the recipient's own ATA for the destination mint
/// may be created, so a crossing can never make the payer fund an
/// account for anyone else or of any other kind.
pub fn plan_destination_account(
    account_exists: bool,
    destination_token_account: &Pubkey,
    recipient: &Pubkey,
    mint: &Pubkey,
) -> DestinationAccountPlan {
    if account_exists {
        return DestinationAccountPlan::Existing;
    }
    if *destination_token_account == derived_destination_token_account(recipient, mint) {
        DestinationAccountPlan::CreateAssociated
    } else {
        DestinationAccountPlan::Missing
    }
}

/// The ATA program's CreateIdempotent instruction (instruction
/// index 1): create the associated token account for
/// (`recipient`, `mint`) at `destination_token_account`, funded by
/// `payer`. Idempotent by design — if the account already exists
/// (created out-of-band after the caller's existence check) the
/// instruction succeeds as a no-op instead of failing the crossing.
/// Accounts, in the ATA program's order: funder (signer), the
/// associated account, the wallet owner, the mint, system program,
/// token program.
pub fn build_create_destination_account_instruction(
    payer: &Pubkey,
    destination_token_account: &Pubkey,
    recipient: &Pubkey,
    mint: &Pubkey,
) -> Instruction {
    Instruction {
        program_id: associated_token_program_id(),
        accounts: vec![
            AccountMeta::new(*payer, true),
            AccountMeta::new(*destination_token_account, false),
            AccountMeta::new_readonly(*recipient, false),
            AccountMeta::new_readonly(*mint, false),
            AccountMeta::new_readonly(system_program::id(), false),
            AccountMeta::new_readonly(spl_token_id(), false),
        ],
        data: vec![1],
    }
}

/// The most lamports one submission may spend creating the
/// destination account: the rent-exempt minimum for a 165-byte SPL
/// token account — (128 + 165) bytes × 3,480 lamports per byte-year
/// × 2 years = 2,039,280. The ATA program charges exactly this for
/// a fresh account and nothing for an existing one, and the plan
/// allows at most one creation per submission, so this is a hard
/// bound on the payer's creation spend per crossing — the creation
/// is funded from the same payer float that pays the submission
/// fee, never from an open-ended source.
pub const DESTINATION_ACCOUNT_RENT_LAMPORTS: u64 = 2_039_280;

/// The submission transaction's fee reserve: the transaction is
/// signed by exactly one key (the payer), so at the base fee of
/// 5,000 lamports per signature the fee is 5,000.
pub const SUBMISSION_FEE_LAMPORTS: u64 = 5_000;

/// Fee-funding bound for a submission that creates the destination
/// account (debate scope-2r4, A-F1 remedy): the payer must hold at
/// least the creation rent plus the transaction fee before the
/// relayer broadcasts. Below the bound the submission is refused
/// with a clear error instead of failing on-chain mid-flight — the
/// crossing stays retryable and the payer's spend per crossing can
/// never exceed this bound.
pub fn creation_funding_sufficient(payer_lamports: u64) -> bool {
    payer_lamports >= DESTINATION_ACCOUNT_RENT_LAMPORTS + SUBMISSION_FEE_LAMPORTS
}

fn associated_token_program_id() -> Pubkey {
    // spl-associated-token-account program id,
    // ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL. A constant for
    // the same reason as `spl_token_id` below.
    Pubkey::new_from_array([
        140, 151, 37, 143, 78, 36, 137, 241, 187, 61, 16, 41, 20, 142, 13, 131, 11, 90, 19, 153,
        218, 255, 16, 132, 4, 142, 123, 216, 219, 233, 248, 89,
    ])
}

fn spl_token_id() -> Pubkey {
    // spl-token program id, TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA.
    // Written as a constant so this crate does not need a spl-token
    // dependency for one pubkey; the programs receive it as an
    // account and check nothing about it beyond passing it to CPI.
    Pubkey::new_from_array([
        6, 221, 246, 225, 215, 101, 161, 147, 217, 203, 225, 70, 206, 235, 121, 172, 28, 180, 133,
        237, 95, 91, 55, 145, 58, 140, 245, 133, 126, 255, 0, 169,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use borsh::BorshDeserialize;
    use bridge_common::{CHAIN_MACHINE, CHAIN_SOLANA, MESSAGE_VERSION};

    fn msg(source: u8, dest: u8, nonce: u64) -> BridgeMessage {
        BridgeMessage {
            version: MESSAGE_VERSION,
            source_chain: source,
            dest_chain: dest,
            nonce,
            source_mint: Pubkey::new_unique(),
            sender: Pubkey::new_unique(),
            recipient: Pubkey::new_unique(),
            amount: 10,
            source_tx: [1u8; 64],
            source_slot: 5,
            expiry_timestamp: 100_005,
            source_timestamp: 5,
        }
    }

    #[test]
    fn receipt_genuineness_requires_owner_and_contents() {
        // Debate scope-2r2 (A-F1): a pre-funded empty account at
        // the receipt PDA, a foreign-owned account, and a
        // program-owned account with the wrong contents must all
        // read as NOT processed; only the program's own receipt
        // for this direction+nonce counts.
        let program = Pubkey::new_unique();
        let receipt = CrossingReceipt {
            discriminator: DISCRIMINATOR_RECEIPT,
            direction: DIR_SOLANA_TO_MACHINE,
            nonce: 7,
            message_hash: [9u8; 32],
            source_tx: [7u8; 64],
            amount: 1_000,
            recipient: Pubkey::new_unique(),
            slot: 123,
            timestamp: 1_700_000_000,
        };
        let bytes = borsh::to_vec(&receipt).unwrap();
        assert!(receipt_is_genuine(&program, &bytes, &program, DIR_SOLANA_TO_MACHINE, 7));
        // Pre-funded empty shell (system-owned, no data).
        assert!(!receipt_is_genuine(
            &solana_program::system_program::id(),
            &[],
            &program,
            DIR_SOLANA_TO_MACHINE,
            7
        ));
        // Right bytes, wrong owner.
        assert!(!receipt_is_genuine(
            &Pubkey::new_unique(),
            &bytes,
            &program,
            DIR_SOLANA_TO_MACHINE,
            7
        ));
        // Genuine receipt, wrong nonce or direction.
        assert!(!receipt_is_genuine(&program, &bytes, &program, DIR_SOLANA_TO_MACHINE, 8));
        assert!(!receipt_is_genuine(&program, &bytes, &program, DIR_MACHINE_TO_SOLANA, 7));
        // Program-owned garbage.
        assert!(!receipt_is_genuine(
            &program,
            &[1u8; 10],
            &program,
            DIR_SOLANA_TO_MACHINE,
            7
        ));
    }

    #[test]
    fn spl_token_id_is_tokenkeg() {
        assert_eq!(
            spl_token_id().to_string(),
            "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA"
        );
    }

    #[test]
    fn associated_token_program_id_is_canonical() {
        assert_eq!(
            associated_token_program_id().to_string(),
            "ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL"
        );
    }

    #[test]
    fn plan_destination_account_only_creates_the_recipient_ata() {
        // Debate scope-2r4 (A-F1): an existing account is never
        // touched; a missing account is created only when it is
        // exactly the recipient's ATA for the destination mint —
        // never for another wallet, another mint, or an arbitrary
        // account the operator happened to name.
        let recipient = Pubkey::new_unique();
        let mint = Pubkey::new_unique();
        let ata = derived_destination_token_account(&recipient, &mint);
        assert_eq!(
            plan_destination_account(true, &ata, &recipient, &mint),
            DestinationAccountPlan::Existing
        );
        assert_eq!(
            plan_destination_account(true, &Pubkey::new_unique(), &recipient, &mint),
            DestinationAccountPlan::Existing
        );
        assert_eq!(
            plan_destination_account(false, &ata, &recipient, &mint),
            DestinationAccountPlan::CreateAssociated
        );
        // Missing and not the ATA: the hard error stays.
        assert_eq!(
            plan_destination_account(false, &Pubkey::new_unique(), &recipient, &mint),
            DestinationAccountPlan::Missing
        );
        // The ATA of a DIFFERENT recipient or mint is not creatable
        // for this message.
        let other = Pubkey::new_unique();
        assert_eq!(
            plan_destination_account(
                false,
                &derived_destination_token_account(&other, &mint),
                &recipient,
                &mint
            ),
            DestinationAccountPlan::Missing
        );
        assert_eq!(
            plan_destination_account(
                false,
                &derived_destination_token_account(&recipient, &other),
                &recipient,
                &mint
            ),
            DestinationAccountPlan::Missing
        );
    }

    #[test]
    fn create_destination_account_instruction_shape() {
        // The ATA program's CreateIdempotent: program, data [1],
        // and the six accounts in the program's order — funder
        // (signer, writable), the ATA (writable), owner, mint,
        // system program, token program.
        let payer = Pubkey::new_unique();
        let recipient = Pubkey::new_unique();
        let mint = Pubkey::new_unique();
        let ata = derived_destination_token_account(&recipient, &mint);
        let ix = build_create_destination_account_instruction(&payer, &ata, &recipient, &mint);
        assert_eq!(ix.program_id, associated_token_program_id());
        assert_eq!(ix.data, vec![1u8]);
        assert_eq!(ix.accounts.len(), 6);
        assert_eq!(ix.accounts[0].pubkey, payer);
        assert!(ix.accounts[0].is_signer && ix.accounts[0].is_writable);
        assert_eq!(ix.accounts[1].pubkey, ata);
        assert!(ix.accounts[1].is_writable && !ix.accounts[1].is_signer);
        assert_eq!(ix.accounts[2].pubkey, recipient);
        assert_eq!(ix.accounts[3].pubkey, mint);
        assert_eq!(ix.accounts[4].pubkey, system_program::id());
        assert_eq!(ix.accounts[5].pubkey, spl_token_id());
    }

    #[test]
    fn creation_funding_bound_is_rent_plus_one_signature_fee() {
        // The bound is the rent-exempt minimum of a 165-byte token
        // account — (128 + 165) * 3,480 * 2 — plus the one-signature
        // base fee. At the bound the submission may proceed; one
        // lamport below it, it must be refused.
        assert_eq!(DESTINATION_ACCOUNT_RENT_LAMPORTS, (128 + 165) * 3_480 * 2);
        let bound = DESTINATION_ACCOUNT_RENT_LAMPORTS + SUBMISSION_FEE_LAMPORTS;
        assert!(creation_funding_sufficient(bound));
        assert!(creation_funding_sufficient(bound + 1));
        assert!(!creation_funding_sufficient(bound - 1));
        assert!(!creation_funding_sufficient(0));
    }

    #[test]
    fn mint_submission_with_creation_creates_before_minting() {
        // Debate scope-2r4 (A-F1): with creation planned, the
        // submission is ed25519 + CreateIdempotent + MintWrapped,
        // and the mint instruction itself is byte-identical to the
        // no-creation one — creation changes nothing downstream.
        let program = Pubkey::new_unique();
        let m = msg(CHAIN_SOLANA, CHAIN_MACHINE, 7);
        let wrapped = Pubkey::new_unique();
        let dest = derived_destination_token_account(&m.recipient, &wrapped);
        let payer = Pubkey::new_unique();
        let plain = build_mint_instructions(&program, &m, vec![], &wrapped, &dest, &payer, false);
        let ixs = build_mint_instructions(&program, &m, vec![], &wrapped, &dest, &payer, true);
        assert_eq!(ixs.len(), 3);
        assert_eq!(ixs[0], plain[0]);
        assert_eq!(ixs[2], plain[1]);
        let create = &ixs[1];
        assert_eq!(create.program_id, associated_token_program_id());
        assert_eq!(create.accounts[1].pubkey, dest);
        assert_eq!(create.accounts[2].pubkey, m.recipient);
        assert_eq!(create.accounts[3].pubkey, wrapped);
    }

    #[test]
    fn unlock_submission_with_creation_creates_before_unlocking() {
        // Same shape in the unlock direction, with the source mint
        // (the account the unlock pays into holds the original
        // token).
        let program = Pubkey::new_unique();
        let m = msg(CHAIN_MACHINE, CHAIN_SOLANA, 9);
        let vault = Pubkey::new_unique();
        let dest = derived_destination_token_account(&m.recipient, &m.source_mint);
        let payer = Pubkey::new_unique();
        let plain =
            build_unlock_instructions(&program, &m, vec![], &vault, &dest, &payer, false);
        let ixs = build_unlock_instructions(&program, &m, vec![], &vault, &dest, &payer, true);
        assert_eq!(ixs.len(), 3);
        assert_eq!(ixs[0], plain[0]);
        assert_eq!(ixs[2], plain[1]);
        let create = &ixs[1];
        assert_eq!(create.program_id, associated_token_program_id());
        assert_eq!(create.accounts[1].pubkey, dest);
        assert_eq!(create.accounts[2].pubkey, m.recipient);
        assert_eq!(create.accounts[3].pubkey, m.source_mint);
    }

    #[test]
    fn mint_instruction_accounts_and_data() {
        let program = Pubkey::new_unique();
        let m = msg(CHAIN_SOLANA, CHAIN_MACHINE, 7);
        let wrapped = Pubkey::new_unique();
        let dest = Pubkey::new_unique();
        let payer = Pubkey::new_unique();
        let ixs = build_mint_instructions(&program, &m, vec![], &wrapped, &dest, &payer, false);
        assert_eq!(ixs.len(), 2);
        // First: the ed25519 precompile instruction.
        assert_eq!(ixs[0].program_id, solana_program::ed25519_program::ID);
        let ix = &ixs[1];
        assert_eq!(ix.program_id, program);
        assert_eq!(ix.accounts.len(), 10);
        assert_eq!(ix.accounts[0].pubkey, config_pda(&program).0);
        assert_eq!(
            ix.accounts[1].pubkey,
            nonce_pda(&program, DIR_SOLANA_TO_MACHINE, 7).0
        );
        assert_eq!(ix.accounts[2].pubkey, wrapped);
        assert_eq!(ix.accounts[3].pubkey, dest);
        assert_eq!(ix.accounts[4].pubkey, authority_pda(&program).0);
        assert_eq!(ix.accounts[5].pubkey, payer);
        assert!(ix.accounts[5].is_signer);
        assert_eq!(ix.accounts[8].pubkey, solana_program::sysvar::instructions::ID);
        let decoded = MachineInstruction::try_from_slice(&ix.data).unwrap();
        match decoded {
            MachineInstruction::MintWrapped { message, .. } => assert_eq!(message, m),
            other => panic!("wrong instruction: {other:?}"),
        }
    }

    #[test]
    fn unlock_instruction_accounts_and_data() {
        let program = Pubkey::new_unique();
        let m = msg(CHAIN_MACHINE, CHAIN_SOLANA, 9);
        let vault = Pubkey::new_unique();
        let dest = Pubkey::new_unique();
        let payer = Pubkey::new_unique();
        let ixs = build_unlock_instructions(&program, &m, vec![], &vault, &dest, &payer, false);
        assert_eq!(ixs.len(), 2);
        assert_eq!(ixs[0].program_id, solana_program::ed25519_program::ID);
        let ix = &ixs[1];
        assert_eq!(ix.accounts.len(), 10);
        assert_eq!(ix.accounts[0].pubkey, config_pda(&program).0);
        assert_eq!(ix.accounts[1].pubkey, vault);
        assert_eq!(ix.accounts[2].pubkey, dest);
        assert_eq!(
            ix.accounts[3].pubkey,
            nonce_pda(&program, DIR_MACHINE_TO_SOLANA, 9).0
        );
        assert_eq!(ix.accounts[4].pubkey, authority_pda(&program).0);
        assert_eq!(ix.accounts[8].pubkey, solana_program::sysvar::instructions::ID);
        let decoded = LockInstruction::try_from_slice(&ix.data).unwrap();
        match decoded {
            LockInstruction::Unlock { message, .. } => assert_eq!(message, m),
            other => panic!("wrong instruction: {other:?}"),
        }
    }
}
