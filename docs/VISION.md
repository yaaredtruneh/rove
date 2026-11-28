# Vision

Status: draft v1 (2026-11-27). The product spec is `docs/SPEC.md`; demos are in
`docs/DEMOS.md`. This doc is where the larger direction lives, and where new ideas
are added as they come up (see "Idea log").

## The end goal: a personal AI OS

An assistant that knows your stuff and gets things done with it. It has four abilities:

| Ability | What it means | Example |
|---|---|---|
| **Find** | Locate anything you have, instantly, by whatever you remember about it | "the lease" → the PDF, before you finish speaking |
| **Read** | Understand it and answer from it, with the source shown | "when can we give notice?" → "60 days, in writing" + the clause |
| **Act** | Do things in apps and services, asking before anything irreversible | Draft the notice email; file the Delta receipt in Ramp |
| **Remember** | Learn your people, preferences, vocabulary, and habits | "the CV" means the 2024 one; flights go to the Fleet Platform cost center |

**Rove is Find**, and the first product. Every other ability depends on it: an
assistant that cannot find the right document reads the wrong one and acts on the
wrong facts. Find is also the hardest to do well and the most trusted, because it
touches everything a person owns.

The strategy: build the best find layer, make it the default way every assistant
(ours and others') reaches personal files, then grow into read, act, and remember.
This can become the company.

### Principles

- **Instant.** Find answers before you finish asking. Speed is what makes it feel
  like thinking rather than searching.
- **Shows its work.** Every answer shows where it came from. Trust comes from sources.
- **Local-first and private.** Your files are indexed where they live. Nothing leaves
  a device unless you allow it, and you can see what did.
- **Available everywhere.** Laptop, phone, voice, any agent. Your stuff should be
  findable from wherever you are.
- **Gets better with use.** Each Rove learns its user.
- **Asks before acting.** Proposals, not surprises, for anything you cannot undo.

## Available everywhere

The world is moving towards everything being reachable all the time; the product
should live there. Files are in three places, and Rove runs next to each:

| Where the files are | Where Rove runs | How other devices reach it |
|---|---|---|
| Your Mac | On the Mac (daemon) | Locally; from elsewhere through an authenticated relay |
| Cloud drives and email (iCloud, Google Drive, Dropbox, Gmail) | Rove Cloud, or on your Mac via synced copies | Directly, from any device |
| Your phone (photos, downloads, notes) | On the phone, through iOS APIs | Locally |

A single query fans out to every source the user has connected and merges the results,
so "the lease" works the same from the Mac, the phone, or an agent.

## Rove on the phone, and by voice

iOS apps are sandboxed: an app cannot index the whole phone the way the Mac daemon
indexes a disk. So the phone app is mostly a client that searches the sources above,
plus on-device indexing of what iOS allows with permission (Photos through PhotoKit,
documents the user shares or opens through Files, contacts, and calendar).

What you would do on the phone, mostly by voice:

- Driving: "What's the gate code for the cabin?" → spoken answer from a note on the
  Mac at home, with the note shown on screen.
- At the doctor: "What was my LDL last time?" → "151, in May", with the lab report.
- Meeting the landlord: "What does the lease say about pets?" → the pet clause.
- Out for dinner: photograph the receipt → it is read on-device, matched to the
  card charge, and filed.
- "Send Sam the Japan itinerary" → finds it, shows it, and shares it after you confirm.

The voice pipeline: on-device speech recognition → query parser (drops filler, extracts
people, dates, types, verbs) → parallel search across sources → answer spoken in one
sentence, with the source on screen. The budget is under a second from end of
speech to answer, which only works because find takes milliseconds.

## Getting better with use

Each Rove should become tuned to its user, entirely on-device:

- **Signals**: which result you opened after which query, how long you stayed, which
  queries you rephrased before finding something, and what you ignored.
- **Query memory**: "cv" → the file you always open for "cv". The strongest and
  simplest signal; it fixes most personal ranking mistakes after one use.
- **Personal vocabulary**: aliases learned from use ("Lola" = grandmother,
  "Northwind" = work, "the cabin" = a folder), and people you search for.
- **Ranking weights**: a small learning-to-rank model over Rove's features (semantic,
  BM25, name, recency, frequency, location), trained locally on these signals.
- **Proof that it helps**: history becomes a private, automatic eval set, so Rove can
  measure whether a change improved ranking for this user before keeping it.

## Where competitors fit

- **Glean** sells AI search and assistants to companies. It connects to a company's
  cloud apps (Google Drive, Slack, Confluence, Jira, Salesforce, and many more),
  indexes them in the cloud while respecting each employee's permissions, and gives
  employees search, answers, and agents over work knowledge. It does not index
  personal laptops. It is a competitor only if Rove moves into hosted company search;
  it also shows that "find and read for knowledge work" is a large business.
- **Apple (Spotlight, Apple Intelligence)** is the biggest risk on the Mac and iPhone:
  it owns the platform and could ship good semantic search. Rove's edge is quality,
  speed, openness to every agent, and working across devices and clouds.
- **Assistants (OpenAI, Anthropic, Google)** are building read and act. They are more
  likely partners than competitors for find: they need access to personal files and
  would rather not build local indexing on every platform.
- **Launchers and cloud search (Raycast, Alfred, Dropbox Dash)** cover parts of find.

## Form factor

No new hardware is needed to start. The phone and laptop are the devices; the value is
software that knows your stuff. Recent dedicated AI gadgets struggled for this reason.

1. Mac: a hotkey panel, the terminal, and agent connections. Where the files are.
2. Phone and voice: a client that reaches every source, plus earbuds and dictation.
3. Possibly an always-on home machine (an existing Mac mini, or a small box) that
   holds files and the index and is always reachable. The closest thing to new hardware.

## Business shape (early thinking)

- Free, local Rove for individuals, including agent access. Wins on quality and speed.
- Paid: sync and the relay (reach your Mac from anywhere), cloud connectors
  (Drive, Dropbox, Gmail), more devices, and larger models.
- Teams later: shared drives and team knowledge, run next to the files.
- The assistant (read, act, remember) grows on top, with Rove as its find layer.
- Name: keep Rove for find; name the assistant once the demos show what it is.
  Candidates so far: Familiar, Hearth, Scout, Atlas, Kin (trademark checks needed).

## Idea log

New ideas go here with a date, even half-formed ones.

- 2026-11-27 — **Expense autopilot**: receipts matched to card charges and filed in
  Ramp (or Brex, Expensify) automatically; the first act-on-your-files demo.
- 2026-11-27 — **Personal form filler**: any web form or PDF form filled from your
  documents, every field cited.
- 2026-11-27 — **Query chips**: the search box shows what it understood (type, date,
  person) as removable chips; makes voice and natural language predictable.
- 2026-11-27 — **Private eval from history**: use each user's own history as an
  automatic, on-device test set for ranking changes.
- 2026-11-27 — **Answer first**: for questions, show the answering sentence above the
  results, with the document underneath.
- 2026-11-27 — **Rove for coding agents**: semantic code search in the agent's workspace
  as a faster alternative to repeated grep.
- 2026-11-27 — **Home index box**: an always-on Mac mini holding your files and index,
  reachable from the phone and cloud agents.
- 2026-11-27 — **Contextual chunks**: a small local model writes a one-line context for
  each chunk ("Lease, termination section") before embedding; run in the background
  on important documents only.
- 2026-11-27 — **Find the answer, not just the file**: a small reranker picks the
  passage that answers a "why" or "how" question; retrieval already finds the right
  file, the highlight is what misses.
- 2026-11-27 — **Sleep when idle**: unload the embedding model after a few idle minutes
  and reload it on the first keystroke, so Rove costs almost nothing when unused.
- 2026-11-27 — **Instant as you type**: cache query embeddings and start filename
  results first, so each keystroke feels immediate even before semantic results land.
- 2026-11-27 — **Live app preview**: searching an open app ("chrome") previews its
  windows, and for browsers its tabs; arrow through them and Enter jumps to that exact
  window or tab. Open tabs and windows also become search results themselves ("the PR I
  had open"), ranked with files. Window titles and switching via the Accessibility API;
  tab titles and URLs via each browser's scripting interface; thumbnails via
  ScreenCaptureKit. Screen Recording and Automation permissions are opt-in, and the
  preview falls back to titles and icons without them.
