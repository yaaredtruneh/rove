# Rove demo list

A running list of demos. Each one should also become an automated eval, so the demo
keeps working. Status: idea → scripted → recorded.

## Launch video (target: about 90 seconds)

1. **Install**: `curl -LsSf https://rove.sh/install.sh | sh` (placeholder URL), then `rove`.
2. **First run**: Rove downloads its model with a progress bar, suggests Documents,
   Desktop, and Downloads, and the user ticks them. Filenames are searchable within
   seconds while content indexing continues in the background.
3. **Content search**: "computer science princeton" → the CV, with the education
   line highlighted in the preview.
4. **Question, not keywords**: "how much notice to leave my apartment" → the lease,
   jumped to "60 days' written notice".
5. **Paraphrase**: "best man speech" → "Toast for Marcus and Elena.docx", with no words
   in common.
6. **Images**: "a picture of a table" → photos of tables; "receipt from the apple store"
   → a photographed receipt found by its text (OCR).
7. **Sound**: "jazz" → music; "voice memo about the wedding" → the memo, with the
   transcript line highlighted.
8. **Live indexing**: create a folder outside the indexed roots, drop in a PDF, run
   `rove index ~/NewFolder`, and search it a second later. With the watcher, edit a
   file and search the new sentence immediately.
9. **Agents**: in Claude or Codex, "fill in this rental application from my
   documents", with citations to the CV, offer letter, and W-2.
10. **Speed**: results update on every keystroke; show the millisecond counter.

## People

| Demo | Shows | Status |
|---|---|---|
| "computer science princeton" → CV, education highlighted | Content search, highlighting | works; CV ranks 2nd today |
| "how much notice to leave my apartment" → lease clause | Questions, preview jump | works |
| "best man speech" → wedding toast | Semantic, no shared words | works |
| "pdf unreasonable effectiveness" → Wigner paper | Type word + content | works (no type parsing yet) |
| "tax return 2017" → the 2017 return, even if filed in 2018 | Dates as signals | idea |
| "the PDF Sam sent me last week" | People, provenance, relative dates | idea |
| "a picture of a table" | Visual image search | idea (v1 requirement) |
| "jazz", "voice memo about the wedding" | Audio search, transcripts | idea |
| Dictate "um, where's my passport renewal checklist" with Wispr | Voice input | works (paste-safe) |
| ↑ to rerun yesterday's search | History | works |
| Type "slack" ⏎ → Slack launches | Apps | idea (Phase 1a) |

## Agents

| Demo | Shows | Status |
|---|---|---|
| **Expense receipts**: the agent lists corporate-card charges missing receipts (e.g. via Ramp's API), finds each receipt with Rove by merchant, amount, and date (PDF in Downloads, emailed invoice, photo of a paper receipt via OCR), uploads it, and fills in the memo and category | Rove as the "find" step in a real workflow; amounts and dates as signals | idea, flagship |
| "When can I give notice on my lease, and how much?" with a citation | Grounded answers from personal files | idea |
| "Fill in this rental application from my documents" | Multi-document extraction with citations | idea |
| "Total my freelance invoices this year and list unpaid ones" | Many searches + reading tables | idea |
| "What did we decide about protobuf, and who owns the follow-ups?" | Across meeting notes | idea |
| "Attach my latest CV to a reply to this recruiter" | Picks the newest version, not the 2019 one | idea |
| "Prepare a packet for my accountant" | Collects every 2023 tax document into one folder | idea |
| Coding agent: "where do we handle robot authentication?" | Semantic search over a codebase, faster than repeated grep | idea |
| "Find the photo of the whiteboard from the offsite and summarize it" | Images + OCR for agents | idea |

## Ideas

- **Live app preview** (idea): type "chrome" → the preview shows Chrome's open windows
  and the tabs in each; arrow through tabs, Enter jumps straight to that tab. "the
  flight booking" → the open tab, ranked alongside the confirmation PDF.
