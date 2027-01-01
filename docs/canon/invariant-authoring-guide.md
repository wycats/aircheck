# Invariant Authoring & Colleague-Validation Guide

How empirical broadcast observations become durable architectural truth in [`docs/canon/broadcast-signal-invariants.md`](broadcast-signal-invariants.md) and [`docs/canon/atsc-wire-baseline.md`](atsc-wire-baseline.md)—without letting single-station quirks, clock artifacts, or parser bugs masquerade as universal laws.

---

## Core Design Axiom

> **Axiom — Preserve Independent Signals and Surface Disagreement**
> Every wire, RF, and schedule signal originates at a distinct point in the broadcast plant (cloud EPG vendor, local PSIP generator, master-control SDI switcher, upstream network or syndicator VANC, RF demodulator). Keep every observed signal and its provenance intact from parsing through analysis, represent independent upstream and local mechanisms separately, and treat disagreement between independent signals as a first-class finding.

Apply this axiom whenever designing parsers, `SessionFacts` extractors, schedule-prior loaders, or invariant predicates: preserve independent signal sources alongside their provenance (e.g., keeping external EPG and on-wire `PSIP EIT` side by side in `SchedulePriors`, retaining `TunerTelemetry`, `D/L/S/V` sub-ratings, auxiliary XDS text fields, and `SCTE-35` sections), and document any deliberate storage-level deduplication boundary explicitly.

---

## 1. Document Boundaries

| Directory | Tense & Role | What Belongs Here |
|---|---|---|
| [`docs/per/`](../per/README.md) | Past-tense empirical logs | Raw field studies, spike results, per-capture tables, and open hypotheses tied to a specific date and corpus. |
| [`docs/rfcs/`](../rfcs/README.md) | Future-tense design proposals | Proposed crates, algorithms, state machines, and trade-offs building on verified invariants. |
| [`docs/canon/`](README.md) | Present-tense verified truth | Protocol baselines and tier-classified invariants that have survived **independent skeptical colleague review**. |

**Rule of thumb:** Never write a freshly noticed pattern straight from a terminal probe into `docs/canon/`. Record the raw evidence in `docs/per/` (or a working draft), run the colleague-iteration loop below, and promote only what survives—at the epistemic tier the evidence actually earns.

---

## 2. Anatomy of a Valid Invariant Entry

Every entry in `broadcast-signal-invariants.md` must include five concrete fields so a reader (or downstream RFC author) can reason locally without re-reading chat history:

1. **ID, Claim & Explicit Scope:** Name the exact wire bytes/fields (`0x14 0x29 → 0x14 0x20`, `708 s1..s6 CLW(0xFF)`) and scope (`North American EIA-608`, `ABC + ION`, `Tested ABC affiliate only`).
2. **Causal Mechanism:** Explain *why* the signal behaves that way—distinguishing physical/wire constraints (2B/frame EIA-608 pre-roll floor), regulatory mandates (`47 CFR § 79.1`, `§ 15.120`), multi-vendor industry QC specs, and single-plant master-control hardware behavior.
3. **Evidence & Honest Denominators:** State corpus duration, number of distinct RF multiplexes/networks, program genres covered, and **both precision and recall**. Explicitly state any exclusions from denominators (for example, separating full local newscasts from commercial breaks inside `XDS == None` spans).
4. **Boundary Conditions & Known Counterexamples:** Every behavioral invariant must state *where it breaks*. If a signal triggers on drama Act returns or fails on uncaptioned local breaks, state that failure mode right next to the claim—never hide it in a footnote.
5. **Parser & Measurement Dependencies:** Note which parser assumptions or clock domains the measurement relies on (e.g., signed 33-bit `pts_90khz` rather than host `observed_at_utc_ms`; anchor-interval MPEG-2 reordering; Sequence/GOP-level `DTG1` retention; CC1 vs. CC2 separation).

---

## 3. The Colleague-Iteration Validation Process

Before adding a new invariant, promoting an invariant from `Tier 3 → Tier 2`, or updating a parser contract in `docs/canon/`, run this five-step loop:

```mermaid
flowchart LR
    P["1. Draft from corpus<br/>(docs/per/ + proposed tier)"] --> R["2. Independent skeptical<br/>colleague review"]
    R --> E["3. Empirical resolution<br/>(targeted corpus / code checks)"]
    E -->|"Survives (possibly narrowed)"| C["4. Promote / revise<br/>docs/canon/"]
    E -->|"Contradicted"| F["4b. Archive in<br/>Falsified Hypotheses"]
    C --> M["5. Multi-tower replication<br/>(Active Falsification Queue)"]
    M -->|"New counterexample or replication"| R
```

### Step 1 — Draft the Claim With Explicit Mechanism & Numbers
Write down what you think you observed, why you think it happens, the exact corpus files/time windows checked, and which epistemic tier you think it earns (`Tier 1`, `Tier 2`, or `Tier 3`).

### Step 2 — Hand Off to an Independent Skeptical Colleague (Fresh Context)
Give a separate reviewer (a fresh subagent or human colleague without the drafting conversation's confirmation momentum) the draft claim, **the exact query/script that produced the summary numbers**, the relevant `aircheck-wire` source files, and access to the raw corpus. Inspecting the actual script (`s - 45s` lookbacks, `'"reset"' in line` greps, `[:5]` sampling) routinely surfaces hidden assumptions that summary tables conceal. Their brief is explicitly **adversarial falsification**, covering five mandatory audit lenses:

1. **Parser Fidelity Audit:** Read the decoder (`mpeg2.rs`, `captions.rs`, `psip.rs`, `ac3.rs`) before trusting JSON event counts. Check for:
   - Silent truncation or buffer caps (e.g., `MAX_GOP_PICTURES = 64` splitting long 1.5s ION/NBC GOPs).
   - Merged channels or shared state (e.g., CC1 `0x14` and CC2 `0x1C` sharing one `last_ctrl` slot, or null frames failing to reset duplicate tracking).
   - Unparsed/skipped opcodes (e.g., querying JSON for `"reset"` when `0x8F` is skipped in `parse_cea708_commands` always yields `0`, regardless of what is on the wire!).
2. **Clock & Quantization Audit:** Verify every sub-second timing or "same-burst" claim against MPEG-2 `pts_90khz` (not GOP-flush-quantized `observed_at_utc_ms`, not coarse byte-offset probes, and not uncalibrated `PSIP STT`).
3. **Full-Corpus, Denominator & Recall Audit:** Never extrapolate from the first 5 matching samples. Audit the *entire* population of hits (checking whether a supposed preamble holds on 10% vs. 90% of hits), audit **denominators and lookback windows** (verifying that non-break spans like full local newscasts aren't mixed into break denominators, and that lookback windows aren't too narrow to see adjacent national pods), measure **recall** across uncaptioned and alternative-mode segments (e.g., `PopOn`-only national ads in `RollUp` news), and inspect sibling subchannels (SD diginets, classic-TV subchannels, paid programming) for counterexamples.
4. **Alternative-Mechanism Audit:** Challenge causal attribution. Ask whether a local master-control caption inserter (station-specific) or a broader physical rule (e.g., zero-preroll drama Act returns) explains the evidence better than attributing it to one vendor or treating it as commercial-exclusive.
5. **Independence & Signal-Preservation Audit:** Verify whether two apparently separate signals are genuinely independent or derived from the same source (e.g., a 1-frame-delayed real-time 608→708 up-converter mirroring 608 commands into 708), and check that the analysis pipeline has not silently discarded or shadowed an independent signal (such as letting an external EPG sidecar hide on-wire `PSIP EIT` or collapsing distinct upstream and local VANC sources into one static label).

### Step 3 — Resolve Every Objection Empirically
Do not argue away a colleague's critique in prose. Run the exact corpus trace, raw-byte check, or cross-tower comparison needed to settle it:
- If the objection reveals a **parser bug**, record the bug in `atsc-wire-baseline.md` (and fix `aircheck-wire` before trusting affected captures).
- If the objection reveals a **boundary condition** (e.g., drama Act returns firing `PaintOn → PopOn` `+29.2s` after an ad), narrow the claim and elevate the trap into the invariant's mandatory boundary conditions.
- If the objection **falsifies** the claim (e.g., `ENM → RCL → EDM → RDC` preamble or bare `PaintOn`), do **not** quietly delete it—record it in **Section 4 (Falsified Hypotheses)** with date, counterexample, and root cause.

### Step 4 — Promote at the Earned Epistemic Tier
Update `docs/canon/broadcast-signal-invariants.md` (and `atsc-wire-baseline.md` if wire-parsing contracts changed), keeping these promotion gates strict:
- **Single-station / single-tower data → max `Tier 3`**, no matter how high the accuracy (even `31/31` recall and zero in-act false positives, like `INV-305`, stays `Tier 3` until replicated!).
- **No contaminated-capture promotion:** A capture with active parser overflows (`gop_buffer_overflow > 0`) or severe RF dropouts can motivate a hypothesis or earn a `Tier-2 Candidate` tag, never satisfy a `Tier 2` replication gate.
- **Multi-network replication (`>= 2` independent broadcasters/networks, clean RF, verified parser) → eligible for `Tier 2`**, and only with explicit precision, recall, and boundary conditions.
- **Physical / wire-encoding / FCC-mandated constraints → `Tier 1`**, citing the governing standard or CFR rule.
- **Code-vs.-canon honesty:** Any newly discovered wire-parsing invariant not yet fixed in `aircheck-wire` must carry an explicit `Pending in aircheck-wire` status note in `atsc-wire-baseline.md` until the patch lands.

### Step 5 — Iterate as New Corpora Land
Every new multi-tower or multi-day corpus runs against the **Active Falsification Queue** (`Section 5` of `broadcast-signal-invariants.md`). When a test closes:
- Promote confirmed `Tier 3` entries to `Tier 2` (or explicitly mark them **Proven Station-Specific** if absent on other towers).
- Demote or archive any `Tier 2` entry broken by new genres, time slots, or networks.
- Add newly surfaced mysteries (like `INV-305`) into the queue for the next capture pass.

---

## 4. Public-Repository Hygiene

`aircheck` is a public engineering repository. Canon documents must stay strictly general and reproducible:
- Identify sources by engineering profile (`tested ABC affiliate`, `ION national mux`, `5-tower local survey`, `19h continuous capture`) rather than local station call signs, physical RF numbers, local virtual channel numbers, personal addresses, room names, local LAN IPs, or personal viewing schedules.
- Keep household-specific RF notes, antenna placements, and local DVR automation configs in private infrastructure repositories outside `aircheck`.
