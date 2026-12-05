# Security Changelog

Every security-relevant change to the bridge, LaunchGuard, PQ
Vault, and the chain configuration, newest first. Maintained by hand: when a
commit changes verification, caps, authorities, replay protection,
or the audit surface, it gets a line here in the same commit or
the next one. Routine docs and test-count syncs are omitted unless
they record a security finding.

- **2026-12-05 — `c955e1e`** Code-review debate round 22
  (scope 4, fourth rotation: bridge-common + proof-bundle;
  two reviewers, debate reconciled, no finding killed).
  `validate_member_set` now rejects small-order (torsion)
  ed25519 member keys — on-curve but weak: no private key
  exists, yet a signature verifies under plain (non-strict)
  verification, the precompile's mode when its strict
  feature is inactive, so an installed weak relayer/admin
  key silently cut the effective quorum (B-F1, High). The
  same validator now rejects an empty set (A-F2, Low
  latent). `check_dynamic_caps_with_bps` rejects bps
  above 10,000 instead of silently disabling the cap
  (A-F3, Low latent). The proof-bundle verifier accepts
  only canonical direction labels in a bundle (A-F1, Low).
  4 new regression tests, reproduced failing first. SBF
  rebuilt: solana_lock.so `91bf0d1d…` (248,704 B),
  machine_bridge.so `f382df1f…` (249,536 B). Localnet
  only; not deployed.

- **2026-12-04 — `7dc05ff`** The round-20 A-F1 remedy
  (operator-approved 2026-12-03): the relayer now
  creates a first-time recipient's destination token
  account inside the submission transaction — the ATA
  program's CreateIdempotent instruction ahead of the
  bridge instruction — instead of the crossing being
  unsubmittable until its attestation expired. Creation
  is narrow and bounded: only the message recipient's
  own associated token account for the destination
  mint, at most one per submission, funded by the
  submission payer, and refused before broadcast
  unless the payer covers the rent-exempt minimum
  (2,039,280 lamports) plus the one-signature fee.
  Missing non-ATA destination accounts keep the hard
  error; existing accounts are validated as before;
  quorum, caps and finality checks untouched. 8 new
  tests (plan/funding unit tests plus two program-test
  drills executing first-time-recipient crossings in
  both directions, creation cost measured at exactly
  the bounded rent). Off-chain relayer only; no
  program change, no SBF rebuild. Localnet only; not
  deployed.

- **2026-12-03 — `ed861e8`** Code-review debate round 20
  (scope 2, fourth rotation: relayer; two reviewers,
  debate reconciled, no finding killed). Config
  validation now caps both safety margins at 1,000,000
  slots — an unbounded margin silently stalled finality
  checks forever. `submit` writes a new `SubmitIntent`
  audit entry before broadcasting, so an executed
  crossing is recorded even if the post-send `Submitted`
  append fails. 2 new regression tests. Survived but
  not patched (Medium): crossings to recipients with no
  existing destination token account are unsubmittable
  and expire — remedy is a payer-funding policy call.
  Off-chain relayer only; no program change, no SBF
  rebuild. Localnet only; not deployed.

- **2026-12-01 — `257e562`** Code-review debate round 18
  (scope 6, third rotation: whole-repo consistency;
  two reviewers, debate reconciled, no finding killed).
  The public status page presented the superseded
  2026-11-18 bridge SBF builds as current; the root cause
  was the current pin in bridge/VERIFY.md writing sizes in
  a form the status generator does not parse, so it fell
  through to the older record. Pin format corrected and
  the page regenerated with the current builds. Stale
  per-crate test counts in nine doc surfaces corrected to
  the measured 252 / 845. Docs only; no program change,
  no SBF rebuild. Localnet only; not deployed.

- **2026-11-29 — `0f6edd1`** Code-review debate round 16
  (scope 4, third rotation: bridge-common + proof-bundle;
  two reviewers, debate reconciled, B conceded the sole
  finding). Proof-bundle `hex_decode_32` used
  `u8::from_str_radix`, which accepts a leading `+`, so a
  non-hex hash string verified as VALID (encoding
  malleability only — decoded bytes still had to equal
  the recomputed hash). The decoder now uses checked
  nibble arithmetic. 1 new regression test. Off-chain
  tooling only; no program change, no SBF rebuild.
  Localnet only; not deployed.

- **2026-11-27 — `fa03117`** Code-review debate round 14
  (scope 2, third rotation: relayer; two reviewers,
  debate reconciled, no finding killed). The startup
  signer-registration gate conflated a paused/killed
  destination with registration, so after a kill (which
  by design leaves burns — the exit path — open) any
  restarted relayer could sign nothing at all; the gate
  now reads the set only, and paused/killed gates only
  per-direction collection/submission. The `Signed`
  audit entry is appended before the attestation is
  published (a failed append previously left a usable
  signature with no evidence trail). Config validation
  rejects colliding local file paths and resolves
  symlinked parents in the shared-directory guard; the
  config vault is cross-checked against the on-chain
  LockConfig; the `run` daemon derives per-recipient
  associated token accounts and caches submitted
  nonces; signature ordering matches its documented
  oldest-first contract; the audit log syncs its parent
  directory on creation; attestation reads enforce the
  64 KiB cap on the bytes actually read. 4 new tests.
  Off-chain relayer only; no program change, no SBF
  rebuild. Localnet only; not deployed.

- **2026-11-26 — `d4a83e1`** Code-review debate round 13
  (scope 1, third rotation: machine-bridge + solana-lock;
  two reviewers, debate reconciled). Lock `Initialize`
  never inspected the source mint account — only the
  vault's parsed mint field was bound to the
  instruction's `source_mint` — so a pre-existing mint
  with a personal freeze authority passed, and that key
  could freeze the custody vault permanently (the
  program has no thaw path, stranding every locked
  token). `Initialize` now takes the source mint
  account appended last (existing account prefix
  unchanged), validates its key, token-program owner
  and initialized `Mint` state, and rejects a freeze
  authority that is neither none nor the
  vault-authority PDA. One Low finding (no explicit
  default-`source_mint` rejection) was killed in debate
  as unreachable through the pinned token program.
  3 new regression tests. SBF rebuilt: solana_lock.so
  `381852c9…` (215,024 B), machine_bridge.so
  `f66454d5…` (215,864 B). Localnet only; not deployed.

- **2026-11-23 — `4782cbc`** Bridge review round 10
  hardening (scope 4, second rotation; two reviewers,
  debate reconciled, every fix reproduced failing-first).
  bridge-common's shared member-set validator now rejects
  an off-curve member key instead of accepting it into a
  relayer set; the proof-bundle CLI (`crossing-proof`)
  reads input files through a capped reader, so a special
  file such as /dev/zero can no longer be read without
  bound. 6 new tests. Shared-crate validation and
  off-chain tooling only; no program instruction change,
  no SBF rebuild in this commit. Local only.

- **2026-11-21 — `8efaa66`** Relayer debate-round
  hardening (scope 2, second rotation; two reviewers,
  debate reconciled, every fix reproduced failing-first).
  The collector skips cross-direction attestation files
  instead of reporting a manufactured disagreement; the
  submitter requires a genuine program-written receipt
  (owner + contents), not mere account existence at the
  receipt PDA; source-transaction discovery pages the
  signature list and verifies each candidate in the
  record's slot; the run loop dedupes audit events per
  process; the stale-file quarantine is repeatable; the
  payer keypair gets the 0600 permission refusal; the
  config shared-directory guard compares normalized
  paths; the audit log's hash decode is byte-wise (no
  panic on crafted non-ASCII input) and its reads stream.
  Off-chain relayer only; programs and SBF unchanged.
  Local only.


- **2026-11-21 — `683767d`** RugCall judge-page fixture
  review close. The fixture bundle's PDA-truth is now pinned
  cross-language: golden vectors generated from the Rust
  program's own seed constructions under the deployed program
  id are compared against the bundle from both Rust and JS, so
  the JS derivation no longer grades itself; the golden config
  vector is the known on-chain config account. The judge page
  discloses that repeated mints are recorded snapshots at
  different states, not simultaneous markets, and the fixture
  config label is documented as a placeholder distinct from
  the derived config PDA. On-chain program unchanged; SBF
  untouched. Devnet only.
- **2026-11-21 — `bd02459`** RugCall judge-page fixture
  integrity fix. The shipped page's pre-seeded fixture
  markets carried readable label addresses that decode to
  33 bytes, so the client's PDA derivation refused every
  seeded buy/claim and no result panel could render; the
  soft-flag market also had no recorded evidence snapshot
  embedded, so its panel showed none. Fixture market,
  live-market and position addresses are now the derived
  PDAs under the deployed devnet program id, every fixture
  label decodes to exactly 32 bytes, the resolved fixture
  markets' evidence hashes were recomputed over the
  corrected records, and the soft-flag market's recorded
  snapshot is embedded in the resolver's fixture format.
  Regression tests exercise buys/claims on the seeded
  markets and the built page's embedded bundle. On-chain
  program unchanged; SBF untouched. Devnet only.
- **2026-11-21 — `b2940d8`** RugCall war-room fix round
  (six-seat internal review of the hackathon entry, blind
  + cross-critiqued; verdict provisional until the
  external seats are reconciled). Resolver: ledger
  entries are mode-tagged and finality is mode-scoped, so
  a dry run can no longer block a live submission or
  overwrite an unconfirmed entry; the signature is
  persisted the moment broadcast succeeds, polling
  failures route into the persisted unconfirmed state,
  and unconfirmed signatures reach a bounded terminal
  state instead of resubmitting blind; `signerFromBytes`
  derives the pubkey from the seed and refuses a keypair
  file whose halves do not belong together;
  `verifyBundle` now checks partial/blocker consistency
  and recomputes the qualifying-trigger split against the
  bundle's expiry; live preflight gained an on-chain
  market-account check. App: the judge page runs an
  explicit fixture mode end-to-end (it previously booted
  in live mode over the demo wallet with an empty board)
  with the real program ID still bound. On-chain program
  unchanged; SBF untouched. Devnet only.
- **2026-11-21 — `68fa4b6`** Positivity guard in
  bridge-common's `validate_message` (external-seat fix
  on the A-F1 timestamp expiry). The four timestamp
  checks bound differences only, so a message whose
  source timestamp and the destination clock reading both
  sat in a non-positive range satisfied all of them while
  naming no real time; `validate_message` now rejects
  `source_timestamp <= 0` or `current_timestamp <= 0`
  with `ExpiredAttestation` before the four checks.
  Localnet only; not deployed.
- **2026-11-21 — `edcfaa9`** War-room follow-up to the A-F1
  timestamp expiry (six-seat internal review of the fix,
  blind + cross-critiqued). Relayer hardening, all
  fail-closed: config loading rejects unknown keys (a
  stale pre-V2 `expiry_window_slots` key previously fell
  back to the default 40,000 s window silently);
  `build_message` enforces the 400,000 s lifetime cap and
  a positive source block time itself; the signer
  plausibility-checks the RPC-reported block time against
  its own clock (veto only); an unparseable pre-V2
  attestation file at a relayer's own path is quarantined
  (renamed `.json.stale`, never deleted) instead of
  bricking that relayer's signing for the nonce. Tests now
  isolate the destination-ceiling and zero-lifetime
  expiry checks and pin the lock program's expiry
  boundary. Docs corrected where they overstated the
  design (destination Clock trust, skew-allowance bound,
  proof-bundle receipt timestamp). On-chain programs
  unchanged; SBF byte-identical to the previous pin.
  Localnet only; not deployed.
- **2026-11-20 — `1b0f96c`** A-F1 fixed: attestation expiry
  moved from a slot basis to a timestamp basis (the
  code-review debate round 7 surviving High, STATUS.md
  P40/P41). The old check compared the destination chain's
  slot against a source-chain expiry, so it rejected every
  honest Machine-to-Solana attestation once slot heights
  diverged and never fired in the other direction.
  `BridgeMessage` is now format version 2 (203-byte
  canonical encoding, `MACHINE-BRIDGE-V2` domain
  separator): `expiry_timestamp` and a signed
  `source_timestamp` are derived from the source
  transaction's block time, and the destination programs
  validate against their own Clock `unix_timestamp`.
  `validate_message` bounds the signed lifetime to
  (0, 400,000] seconds and rejects far-future expiries and
  post-dated source times, so a quorum-signed message can
  neither be stockpiled for later first use nor
  pre-positioned. The relayer fails closed on a source
  transaction with no block time; its expiry window config
  is now in seconds. SBF rebuilt: solana_lock.so
  `42bbfadc…` (212,840 B), machine_bridge.so `e8b85254…`
  (215,832 B). Localnet only; not deployed.
- **2026-11-20 — `852a74d`** RugCall's resolver gains a
  live submission path behind its dry-run rails, and the
  market front end lands under `rugcall/app/`. The live
  path shares the dry-run decision code (the existing
  suite passes unmodified), refuses in a fixed preflight
  order before any signing is attempted — including the
  still-current case of no deployed program — and writes
  a processed-ledger entry only after a confirmed
  submission, so a crashed or rejected submission stays
  retryable. The front end's demo wallet is a simulation
  that signs nothing and fabricates no signatures;
  fixture data is labelled as fixture data in the page,
  and the judge page's lifecycle replay is generated by
  running the resolver over the recorded fixtures rather
  than written by hand. No deployment has happened: the
  devnet keypairs remain at 0 SOL and every program id
  in the tree is null. The audit surface of the existing
  programs is unchanged.
- **2026-11-20 — `54aca89`** RugCall's off-chain resolution
  path lands in dry-run form. The Solana OS verdict kernel is
  extracted to `rugcall/app/evidence.js` with the kernel
  functions verbatim (a source diff-check and a boundary-grid
  comparison against the original run in `make verify`, so a
  silent divergence between the two implementations fails the
  build), and the resolver (`rugcall/resolver/`) that will
  post ResolveMarket is built to fail closed: it never
  resolves on partial evidence, never emits the all-zero
  evidence hash the program refuses, lets trigger event
  timestamps — not detection times — decide boundary cases,
  and keeps the permissionless-cancel gate strict. It signs
  and submits nothing; live mode is a refused stub, and
  devnet deployment has still not happened. The audit
  surface of the existing programs is unchanged.
- **2026-11-20 — `a5795b4`** RugCall terminal handlers land;
  the program is complete. ResolveMarket is resolver-only
  (the authority check runs before any market state is read,
  so a non-resolver cannot probe market state through its
  error codes), validates the outcome / hard-trigger /
  evidence-hash payload in field order, refuses the all-zero
  evidence hash, and closes the LiveMarket lock in the same
  instruction with its rent paid to the market creator.
  Claim never writes the market account: pools, outcome and
  resolution data are frozen at resolution, payouts are
  computed from the stored pools only, and the frozen branch
  precedence (cancelled → refund; zero winning pool →
  refund; no winning stake → refuse; otherwise pro-rata)
  keeps the vault solvent for every claim order — the
  conservation invariant is asserted after every claim in
  the test suite, with the exact floor-dust remainder
  pinned. CancelMarket's permissionless path compares
  against a checked-arithmetic grace deadline that fails
  closed at the i64 boundary instead of wrapping open.
  Devnet-only crate; the audit surface of the existing
  programs is unchanged.

- **2026-11-20 — `fb629f1`** RugCall core handlers land:
  InitializeConfig, CreateMarket and BuyPosition are
  implemented (ResolveMarket, Claim and CancelMarket remain
  `NotImplemented` stubs). The security-relevant shape, for
  the record: InitializeConfig is bound to the program's
  upgrade authority (ProgramData proof, the bridge F-1
  pattern) and verifies the collateral mint — a real,
  initialized classic SPL mint with 6 decimals — before
  recording it, because Config has no update path afterwards;
  CreateMarket enforces one live market per mint through the
  LiveMarket lock and gives the market PDA sole authority
  over its vault; BuyPosition runs all of its checked
  arithmetic (side pool, position side, prospective total)
  before the balance check and the transfer, so an
  overflowing buy is refused with the program's own error,
  and credits pool and position by exactly the transferred
  amount — the conservation invariant Claim will rely on.
  Devnet-only crate; the audit surface of the existing
  programs is unchanged.

- **2026-11-20 — `8c53c16`** Code-review debate round 7
  (scope 1, second rotation: machine-bridge + solana-lock;
  two independent reviewers, debate, reconcile; 7 findings
  raised, 5 fix groups fixed, 6 new regression tests all
  reproduced failing pre-fix). Machine `Initialize` rejects
  a pre-minted wrapped mint (existing supply was unbacked
  yet redeemable against honest deposits) and a default
  `source_mint`; Lock `Initialize` rejects a vault with a
  personal close authority or a pre-loaded balance;
  `Deposit`/`Burn` reject a default destination. One High
  finding survived but was not patched — attestation expiry
  compares a destination-chain slot to a source-chain
  expiry; its remedy is a protocol design decision,
  recorded in STATUS.md P40 and AUDIT.md. SBF rebuilt:
  solana_lock.so `d1ab3d00…` (212,136 B),
  machine_bridge.so `ea5e5cf9…` (215,512 B). Localnet
  only; not deployed.

- **2026-11-20 — `0396fc8`** New program crate `rug-call`
  (devnet-only prediction market; AUDIT.md scope note of the
  same date records that it is not part of Scope A and gates
  nothing). The audit surface of the existing programs is
  unchanged. The new crate's security-relevant shape, for the
  record: payouts are computed from pools stored in the market
  account (never the live vault balance, which stray transfers
  can inflate), pools freeze at resolution so payouts cannot
  depend on claim order, one `claimed` flag covers the payout
  and both refund paths, and resolution is bound to a non-zero
  evidence hash posted by the single resolver key in Config.
  Handlers are stubs at this commit; the invariants land with
  their implementations and tests.

- **2026-11-19 — `ba65722`** Code-review debate round 6
  (whole-repo consistency pass; two independent reviewers,
  debate, reconcile; 19 findings raised, 14 merged groups
  survived, none killed). Documentation was the defect — no
  program behaviour changed and no SBF was rebuilt. The
  security-relevant corrections: the docs claimed a multisig
  + 48h timelock on program upgrades and cap changes; no
  timelock exists in the code, `set_cap` is 2-of-3-admin and
  effective immediately, the upgrade authority is a single
  loader key, and the vault ceiling is Initialize-only with
  no raise path — BRIDGE.md, AUDIT.md, DEPLOY-BRIDGE.md, and
  bridge/README.md now state this, with a multisig + timelock
  recorded as a deployment-gate requirement. BRIDGE.md's
  pause tables, kill-switch, and freeze-authority claims and
  WHITEPAPER.md's governance list (which omitted `set_cap`)
  were corrected to the code; SECURITY.md's bounty scope now
  covers LaunchGuard and PQ Vault (AUDIT.md Scope A). Stale
  test counts and the LIMITATIONS.md compute-unit and
  audit-status claims were corrected to the measured state
  (repo total unchanged at 342). One comment-only code touch
  (relayer watcher header, nonce wording). Localnet only;
  not deployed.

- **2026-11-19 — `f8b1663`** Code-review debate round 5
  (ops/ + bridge/deploy/ + scripts; two independent reviewers,
  debate, reconcile; 26 new behaviour tests, 16 reproduced
  failing pre-fix). Security-relevant fixes: `install.sh`
  verifies the pinned Agave 2.3.13 release sha256 before
  extracting the binaries that generate production keys;
  `check-cluster.sh` can no longer certify a failed transfer
  or a delinquent validator as healthy; `generate-genesis.sh`
  refuses an empty network identity; `generate-keys.sh
  --force` refuses once a genesis binds the keys;
  `livenet/start-validator.sh` verifies the identity keypair
  against the genesis and validates the advertised gossip IP;
  the DEPLOY-BRIDGE.md key ceremony is per-operator with
  silent generation (previously: all bridge keys born on one
  host, all seed phrases printed to stdout); `caps.py` caps
  are exact and bounded to (0, 100]; `reconcile.py` binds the
  vault account and decimals before comparing; `build-sbf.sh`
  builds via the pinned `sbf-Cargo.lock` scratch-tree method.
  No program change; SBF unchanged. Fork/ops suite 23 → 49;
  repo total 316 → 342. Localnet only; not deployed.
- **2026-11-19 — `17aae0f`** LaunchGuard dust-floor war-room
  follow-up (`programs/crates/launch-guard/tests/dust_floor.rs`).
  The reconciled six-seat war room of 2026-11-19 is the review
  of record for the dust floor; the entry below was written
  when the code landed, earlier the same day, and its
  "before shipping" phrasing is corrected here — the room
  concluded after the code commits, before any deployment or
  submission, neither of which has happened. Six new tests
  close the correctness seat's gaps: supply 1 at floor 1 and
  below a larger floor, the `u64::MAX`-supply share through
  the u128 path, a program-owned config with a bad
  discriminator or trailing garbage failing registration
  closed, and the second-Initialize error precedence. Tests
  only; no program change; SBF unchanged (`8153dd4f…`,
  139,352 B). LaunchGuard suite 62 → 68; repo total
  310 → 316. Localnet only; not deployed.
- **2026-11-19 — `5b37d7b`** LaunchGuard dust floor
  (`programs/crates/launch-guard/`; spec
  `programs/LAUNCH-GUARD.md`). LaunchGuard's audit surface
  grows: a fifth instruction, `Initialize`, creates a config
  PDA carrying a minimum lock size in raw units, enforced by
  `RegisterAndLock` on top of the 10% share. Initialize is
  one-time and bound to the program's upgrade authority —
  proven against the ProgramData account by a check mirrored
  from bridge-common's `verify_upgrade_authority` (self-audit
  F-1 pattern); the mirror is now pinned by unit tests for
  every structural rejection (wrong address, wrong owner,
  truncated data, wrong variant, immutable program).
  Registration before Initialize fails closed
  (`ConfigNotInitialized`); no instruction changes the floor
  afterwards. **Breaking instruction-ABI change:**
  `RegisterAndLock` takes the config PDA as a tenth account
  (appended last); the pre-floor 9-account form fails with
  `NotEnoughAccountKeys`. The program is not deployed and
  has no live clients. Six-seat review before shipping;
  LaunchGuard suite 35 → 62; SBF rebuilt: launch_guard.so
  `8153dd4f…` (139,352 B, deterministic). Repo total
  283 → 310. Localnet only; not deployed.
- **2026-11-19 — `8ca345c`** PQ Vault prototype program added
  (`programs/crates/pq-vault/`; design `programs/PQ-VAULT.md`,
  record `programs/PQ-VERIFY.md`). A new custody program joins
  the audit surface: a cold-storage vault whose withdrawals
  are authorized only by RFC 8391 WOTS+ one-time signatures
  (SHA-256, w=16, len=67) — no Ed25519 key anywhere in the
  withdrawal or rotation path can move funds. One-time
  discipline is enforced by the program, not by user care: up
  to 16 commitments per vault, strict in-order spend via
  `next_key_index`, the index increments before the token
  transfer runs, rotation replaces the whole set only on a
  one-time signature from the next unconsumed key, and
  exhaustion without a chained rotation freezes the remainder
  fail-closed. The 2,144-byte signature is delivered in chunks
  through a buffer account bound to the exact withdrawal
  digest (domain-separated: vault, key index, destination,
  amount, mint), so a signature authorizes exactly one
  withdrawal of exactly one amount to exactly one destination.
  17 tests (4 unit + 13 integration), all twelve of the design
  note's required tests, green natively and against the SBF
  build. Measured verification cost: ExecuteWithdrawal
  337k–395k CU, RotateKeys 380k–393k CU (SBF) — verifying
  transactions must request a raised compute budget; the
  design estimate (50k–120k) did not survive measurement and
  is corrected in the design note. SBF built: pq_vault.so
  `b6a52b93…` (148,944 B, deterministic). Programs workspace
  46 → 63; repo total 266 → 283. Localnet only; not deployed.
- **2026-11-18 — `236257b`** Code-review debate round 4
  (bridge-common + proof-bundle; two independent reviews,
  every finding debated to a conclusion, every fix reproduced
  failing first). **MintWrapped source-mint binding (High):**
  `MachineConfig` had no source-mint field, so a quorum
  attestation for a deposit of a different asset sharing the
  relayer set minted this deployment's wrapped tokens unbacked
  (the Unlock side was bound in round 1; this was its leftover
  B2). `MachineConfig` gains `source_mint` (LEN 334 → 366),
  `Initialize` registers it, `MintWrapped` rejects a mismatched
  `message.source_mint`, and the relayer cross-checks the
  on-chain value at startup. **Bounded attestation lifetime:**
  `validate_message` now rejects `expiry_slot - source_slot >
  1,000,000` and expiry before the source slot (leftover B8) —
  a quorum-signed message can no longer be a permanent bearer
  instrument. **Zero-authority guards:** the shared verifiers
  reject quorum 0 / above the set size and admin threshold 0 /
  above the set size (previously an empty signature list
  verified). **ed25519 builder:** refuses more than
  `MAX_RELAYERS` signatures instead of silently truncating the
  count/offset fields. **Proof-bundle verifier:** a non-ASCII
  message hash is rejected instead of panicking; zero-amount
  bundles are rejected; export stamps the protocol quorum (a
  stronger 5-of-5 collection no longer fails its own
  verification); the report carries the relayer set and
  verification can pin it (`--expected-relayers`); CLI input
  files are capped at 1 MiB; the receipt and relayer-set
  claims are downgraded to what offline verification
  establishes. 9 new regression tests (bridge workspace
  188 → 197). SBF rebuilt: solana_lock.so `a22bccd8…`
  (211,744 B), machine_bridge.so `7d0ab41f…` (215,312 B).
- **2026-11-18 — `10840ba`** Code-review debate round 3
  (LaunchGuard; two independent reviews, every finding debated
  to a conclusion before any fix). One code fix: `ExtendLock`
  capped extensions against `clock.slot + MAX_LOCK_SLOTS`, a
  sliding window — a lock registered at the 5-year maximum
  could be extended again after any time passed, and repeated
  extensions made the total duration unbounded, contradicting
  the documented maximum lock period (reproduced before the
  fix). The cap is now `registered_slot + MAX_LOCK_SLOTS` with
  checked arithmetic. 1 new adversarial regression test
  (LaunchGuard 34 → 35). Three agreed findings were closed as
  documented limits in `programs/LAUNCH-GUARD.md` because no
  on-chain check can decide them: registration is
  permissionless and first-come among ≥10% holders, so the
  record's creator is the registrant, not a verified issuer;
  a holder account frozen before freeze-authority revocation
  stays frozen forever and is invisible to the program; the
  reputation counters are unweighted, so a dust-supply
  completion counts the same as a large launch. Killed in
  debate: the unchecked `clock.slot` additions are unreachable
  at any real slot height. SBF rebuilt: launch_guard.so
  `9aceb092…` (135,416 B).
- **2026-11-18 — `e0d0a24`** Receipt indexer (new off-chain
  tooling, no program change): a crossing receipt PDA can now be
  resolved to the single transaction that created it, with the
  receipt parsed strictly and the transaction cross-pinned to
  the slot the receipt itself records. Failed replay attempts
  against a nonce are skipped during resolution; extra
  successful signatures for a receipt PDA are flagged as an
  anomaly in the emitted record. This is the audit trail the
  Ankr-style recycled-receipt attack (Nov 2026) would have to
  survive. 15 new tests; bridge workspace 173 → 188.
- **2026-11-17 — `9cf00cf`** Code-review debate round 2
  (relayer; two independent reviews, every finding debated to a
  conclusion before any fix). Fixes: quorum collection counts
  only individually verified signatures (junk exchange files are
  skipped, verified disagreement still fails closed, attestation
  files cannot be silently overwritten with a different
  message); the source transaction is bound to the event
  record's slot and the source-transfer check requires the SPL
  Token program and a successful transaction; the audit log is
  verified before publishing/signing and before sending, its
  default path leaves the shared directory, and persistence
  writes are fsynced; the `run` loop validates its destination
  account at startup, scans all signed-but-unprocessed nonces,
  skips receipt-proven nonces, and verifies the destination
  token account's mint and owner; collection uses the on-chain
  quorum and refuses paused/killed destinations; config, state
  and keypair-file validation hardened; the watcher refuses an
  enrich result that differs from the finality-checked record.
  6 new regression tests (relayer 54 → 60). Killed in debate:
  the missing relayer-side cap check is intentional layering
  (caps are destination state, enforced on-chain). Recorded,
  not patched: `Submitted` is still logged on RPC acceptance
  without a confirmation poll, and there is no single-instance
  lock against two relayer processes sharing one config.
- **2026-11-17 — `0efccbc`** Code-review debate round 1
  (machine-bridge + solana-lock; two independent reviews, every
  finding debated to a conclusion before any fix). Six fixes:
  (1) `Unlock` never compared the attested message's
  `source_mint` to the config's — a quorum attestation for a
  different asset sharing the relayer set released this vault's
  tokens; now bound. (2) Machine `Initialize` discarded the
  parsed mint: a personal mint authority (unbacked minting
  outside caps/quorum, surviving program immutability) or freeze
  authority passed; now the mint authority must be the
  bridge-authority PDA and any freeze authority that PDA or
  none. (3) Lock `Initialize` trusted `TokenAccount::unpack`
  bytes with no token-program owner or account-state check; both
  now required. (4) `Unlock` accepted the vault itself as
  destination (a no-op transfer that still debited
  `total_locked`) and `MintWrapped` accepted the authority PDA
  as recipient (unburnable tokens, stranded backing); both
  rejected. (5) `Burn` did not pin its mint account; pinned.
  (6) The config PDA was re-derived in only the two attested
  paths; every handler in both programs now re-derives it.
  8 new regression tests; bridge SBF binaries rebuilt
  (`e0586b19…` / `56d23895…`). Recorded, not patched (design
  decisions): over-cap burns/deposits can strand a crossing,
  MintWrapped attestations cannot yet be bound to a source mint
  (no such field in the Machine config), attestation expiry has
  no program-side maximum, and direct transfers into the vault
  remain unrecoverable.
- **2026-11-17 — `8e84d18`** LaunchGuard CloseVault (external
  review triage). The review's stuck-funds point was real: the
  vault is a normal SPL token account, anyone can transfer extra
  tokens into it, and `Release` moves exactly `locked_amount`,
  so the excess was permanently stuck. New instruction
  `CloseVault` — creator only, gated on the record's Released
  state (set only after the full locked amount has left the
  vault) — sweeps the residual to the creator and closes the
  vault account, returning its rent. Locked or
  expired-but-unreleased launches always fail it (new error
  `NotReleased`); it has no path to any part of the lock, and it
  carries the same record-PDA re-derivation check as
  ExtendLock/Release. The review's second code claim — a missing
  record-PDA re-derivation check in ExtendLock and Release —
  was verified **not present in the code**: the assertion has
  been in both instructions since `93b5cd9` (2026-11-16), the
  reputation PDA is bound the same way in RegisterAndLock and
  Release, and dedicated wrong-address regression tests cover
  all of it (a forged Released record at a wrong address is now
  also pinned against CloseVault). The remaining four points
  are the standard's documented scope (10% floor vs the unlocked
  90%, no LP locking, per-keypair reputation, slot-based locks /
  unaudited) — LAUNCH-GUARD.md wording tightened, no economics
  changed. 5 new tests; launch_guard.so rebuilt
  (`915dc769…`, 135,488 B).
- **2026-11-16 — `7cd6f5b`** Self-audit fixes (REVIEW-1: the
  audit method turned on Machine's own code; 4 findings, each
  PoC-proven in a scratch copy first). (F-1, High) `Initialize`
  in both bridge programs was permissionless — the first caller
  after deployment set relayers/admins/caps, and machine-bridge
  accepted `wrapped_mint` from instruction data unvalidated.
  Initialize now requires the program's ProgramData account and
  the payer must equal the recorded upgrade authority
  (`bridge_common::verify_upgrade_authority`); machine-bridge
  validates the wrapped mint as a real mint account. (F-2,
  Medium) PDA creation in all three programs is create-or-adopt:
  a pre-funded empty system-owned PDA shell is topped up,
  allocated, and assigned instead of permanently blocking the
  crossing / registration / deployment it targets. (F-3, Low)
  one shared `bridge_common::validate_member_set` (default keys
  and duplicates rejected) now serves `Initialize` and
  `SetRelayers` in both bridge programs. (F-4, Low) LaunchGuard
  minimum lock uses ceiling division — supply 19 requires a
  2-token lock (the floor computation admitted 1 token = 5.26%).
  Same commit, defense in depth: token program pinned to
  `spl_token::id()` in Deposit / Unlock / MintWrapped / Burn,
  and the relayer's source-transfer verification is bound to the
  record's creating instruction (one transfer can no longer
  satisfy two same-amount records in one batched transaction).
  21 new tests; all three SBF binaries rebuilt.
- **2026-11-16 — `e14c539`** Relayer watcher trust audit (Coreum
  lesson, Aug 2026): the watcher's sender extraction only scanned
  top-level instructions, but the deposit's token transfer is a CPI
  of the Deposit instruction — on a real deposit transaction it
  found no transfer and refused to sign, and a batched transaction
  with an unrelated top-level transfer would have yielded the wrong
  sender. The watcher now verifies the source transfer behind each
  event (into the vault for a deposit, burning the wrapped mint
  for a burn, exactly the record's amount) before signing, and
  fails closed otherwise. Off-chain only; no program change.
- **2026-11-15 — `8369f99`** Three features, each changing the
  audit surface and recorded here per this file's rule: (1)
  **crossing receipts** — MintWrapped and Unlock now create a
  receipt PDA (message hash, source tx, amount, recipient, slot,
  timestamp) in the same transaction as the value move; the
  destination instruction account lists grew by one account on
  both programs and in the relayer's builders. (2) **Automatic
  cap tightening** — the lock program's Unpause now sets
  `tightened_until_slot` (new LockConfig field) one window out;
  unlocks inside the window use quarter-strength dynamic caps.
  (3) **LaunchGuard reputation PDA** — per-creator
  registered/completed counters, incremented only by
  RegisterAndLock and Release. Same round, test-only: sysvar
  parser adversarial tests, hash-binding coverage for every
  message field, cap-overflow boundaries, relayer-rotation
  end-to-end test, 45-crossing volume drill.
- **2026-11-15 — `b9d98d3`** Precompile parser adversarial tests:
  extra instructions, malformed offsets, cross-instruction
  references, duplicate signers, wrong-hash entries — the parser
  attack surface is now pinned by deterministic tests, not only
  fuzzing. AUDIT.md names the parser as the highest-risk component
  in plain language.
- **2026-11-15 — `4a83a7a`** Nonce-gate hardening: the four value
  paths' inline nonce-PDA checks moved into one shared, unit-tested
  helper (`check_nonce_unprocessed`), removing a class of
  copy-drift risk in replay protection.
- **2026-11-15 — `701c012`** Fuzzing found a real bug: upstream
  instructions-sysvar helpers sliced without length checks and
  panicked on malformed sysvar data. The sysvar is now parsed
  in-crate with every read bounds-checked; malformed input returns
  MissingAttestation, never a panic. cargo-fuzz targets, Makefile,
  and CI added in the same commit.
- **2026-11-15 — `f3e1f62`** Localnet checklist round: wrong-account
  and boundary adversarial tests (dynamic-cap exactly-1% passes /
  +1 fails, LaunchGuard freeze-authority and 9.99%-lock cases), and
  the full local end-to-end drill (deposit→mint, burn→unlock,
  pause mid-flow, relayer disagreement) added and passing.
- **2026-11-15 — `f4012ca`** Wrong-destination-account tests for
  the mint path (wrong owner → Unauthorized with the nonce left
  unconsumed and retryable; wrong mint → InvalidAccountData).
- **2026-11-14 — `e388aca`** Attestation verification switched from
  in-program ed25519-dalek to the ed25519 precompile + instructions
  sysvar (signatures no longer travel in program payloads). Dynamic
  percentage caps added on the Solana unlock path (1% per tx / 5%
  per window of the live locked total) on top of the absolute caps.
  LaunchGuard rejects Token-2022 mints. Adversarial tests: expiry
  boundary, reordered and duplicate signature sets, nonce gap.
- **2026-11-14 — `210df59`** LaunchGuard shipped: registration
  requires revoked mint + freeze authorities and a ≥10% / ≥30-day
  slot-based lock in a program vault; locks extend-only. Free
  security pass recorded in AUDIT.md (cargo audit dispositions,
  clippy).
- **2026-11-14 — `e04a8b7`** Bridge relayer built: finalized-only
  signing (+16 slots), deterministic message construction, 3-of-5
  quorum collection with disagreement blocking, dry-run unless
  explicitly enabled.
