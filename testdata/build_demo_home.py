# /// script
# requires-python = ">=3.11"
# dependencies = ["reportlab==4.2.5", "python-docx==1.1.2"]
# ///
"""Build testdata/demo-home: a realistic, deterministic fake home folder.

All text is authored for this project (no third-party documents). Output is
committed so Rust tests never need Python. Rebuild with:

    uv run testdata/build_demo_home.py

Content uses a tiny markup shared by every output format:
    "# "  heading        "- "  bullet        "| a | b |"  table row
    blank line separates paragraphs.
"""

from __future__ import annotations

import io
import random
import shutil
import zipfile
from datetime import date, timedelta
from pathlib import Path

from docx import Document
from reportlab.lib.pagesizes import LETTER
from reportlab.lib.styles import getSampleStyleSheet
from reportlab.lib.units import inch
from reportlab.platypus import ListFlowable, ListItem, Paragraph, SimpleDocTemplate, Spacer, Table
from xml.sax.saxutils import escape

ROOT = Path(__file__).resolve().parent / "demo-home"
FIXED_ZIP_TIME = (2024, 1, 1, 0, 0, 0)


# ---------------------------------------------------------------- rendering


def blocks(markup: str):
    """Yield (kind, value) blocks from the shared markup."""
    para: list[str] = []
    table: list[list[str]] = []

    def flush():
        nonlocal para, table
        if para:
            yield ("p", " ".join(para))
            para = []
        if table:
            yield ("table", table)
            table = []

    for raw in markup.strip("\n").splitlines():
        line = raw.strip()
        if not line:
            yield from flush()
        elif line.startswith("# "):
            yield from flush()
            yield ("h", line[2:])
        elif line.startswith("- "):
            yield from flush()
            yield ("li", line[2:])
        elif line.startswith("|"):
            if para:
                yield from flush()
            table.append([c.strip() for c in line.strip("|").split("|")])
        else:
            if table:
                yield from flush()
            para.append(line)
    yield from flush()


def to_markdown(markup: str) -> str:
    out = []
    for kind, value in blocks(markup):
        if kind == "h":
            out.append(f"## {value}" if out else f"# {value}")
        elif kind == "li":
            out.append(f"- {value}")
        elif kind == "table":
            out.append("| " + " | ".join(value[0]) + " |")
            out.append("|" + "---|" * len(value[0]))
            out.extend("| " + " | ".join(r) + " |" for r in value[1:])
        else:
            out.append(value)
        out.append("")
    return "\n".join(out).rstrip() + "\n"


def to_text(markup: str) -> str:
    out = []
    for kind, value in blocks(markup):
        if kind == "h":
            out.append(value.upper() if not out else value)
        elif kind == "li":
            out.append(f"* {value}")
        elif kind == "table":
            out.extend("    ".join(r) for r in value)
        else:
            out.append(value)
        out.append("")
    return "\n".join(out).rstrip() + "\n"


def write_pdf(path: Path, markup: str, title: str) -> None:
    styles = getSampleStyleSheet()
    story = []
    first = True
    for kind, value in blocks(markup):
        if kind == "h":
            story.append(Paragraph(escape(value), styles["Title" if first else "Heading2"]))
        elif kind == "li":
            story.append(ListFlowable([ListItem(Paragraph(escape(value), styles["BodyText"]))], bulletType="bullet"))
        elif kind == "table":
            story.append(Table([[escape(c) for c in r] for r in value], hAlign="LEFT"))
            story.append(Spacer(1, 0.1 * inch))
        else:
            story.append(Paragraph(escape(value), styles["BodyText"]))
        first = False
    doc = SimpleDocTemplate(str(path), pagesize=LETTER, title=title, author="", invariant=1)
    doc.build(story)


def write_docx(path: Path, markup: str, title: str) -> None:
    d = Document()
    first = True
    for kind, value in blocks(markup):
        if kind == "h":
            d.add_heading(value, level=0 if first else 1)
        elif kind == "li":
            d.add_paragraph(value, style="List Bullet")
        elif kind == "table":
            t = d.add_table(rows=len(value), cols=len(value[0]))
            for i, row in enumerate(value):
                for j, cell in enumerate(row):
                    t.cell(i, j).text = cell
        else:
            d.add_paragraph(value)
        first = False
    buf = io.BytesIO()
    d.save(buf)
    # Rewrite the ZIP with fixed timestamps so rebuilds are byte-identical.
    with zipfile.ZipFile(buf) as src, zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as dst:
        for info in sorted(src.infolist(), key=lambda i: i.filename):
            data = src.read(info.filename)
            if info.filename == "docProps/core.xml":
                data = b'<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>' + escape(title).encode() + b"</dc:title><dc:creator>Daniel Reyes</dc:creator></cp:coreProperties>"
            dst.writestr(zipfile.ZipInfo(info.filename, FIXED_ZIP_TIME), data)


def doc(rel: str, markup: str) -> None:
    path = ROOT / rel
    path.parent.mkdir(parents=True, exist_ok=True)
    title = next((v for k, v in blocks(markup) if k == "h"), path.stem)
    ext = path.suffix.lower()
    if ext == ".pdf":
        write_pdf(path, markup, title)
    elif ext == ".docx":
        write_docx(path, markup, title)
    elif ext in (".md", ".markdown"):
        path.write_text(to_markdown(markup))
    else:
        path.write_text(to_text(markup))


def raw(rel: str, content: str | bytes) -> None:
    path = ROOT / rel
    path.parent.mkdir(parents=True, exist_ok=True)
    if isinstance(content, bytes):
        path.write_bytes(content)
    else:
        path.write_text(content)


# ---------------------------------------------------------------- authored documents


def career():
    doc("Documents/Career/Daniel_Reyes_CV_2024.pdf", """
# Daniel Reyes
Senior Software Engineer · Oakland, CA · daniel.reyes@fastmail.com · (510) 555-0143

# Summary
Backend and infrastructure engineer with eleven years of experience building payment systems, storage services, and developer tooling. I like making slow things fast and flaky things boring.

# Experience
Northwind Robotics — Staff Software Engineer, Fleet Platform (2022–present). Lead a team of six building the telemetry pipeline for 4,000 warehouse robots. Cut ingest latency from 9 seconds to 400 milliseconds by replacing a Kafka fan-out with a partitioned write-ahead log.

Stripe — Senior Software Engineer, Ledger (2017–2022). Designed the double-entry reconciliation service that matches 30 million card transactions per day. Migrated the ledger from MySQL to a sharded Postgres cluster with zero downtime.

Dropbox — Software Engineer, Sync Engine (2013–2017). Worked on the Rust rewrite of the desktop sync engine. Owned conflict resolution and the file-system watcher on macOS.

# Education
Princeton University — B.S.E. in Computer Science, Class of 2013. Graduated magna cum laude. Senior thesis: Lock-Free Hash Tables for Multicore Garbage Collectors, advised by Prof. Margaret Liu. Teaching assistant for COS 217, Introduction to Programming Systems.

# Skills
Rust, Go, Python, PostgreSQL, Kafka, Kubernetes, distributed systems, performance engineering, on-call leadership.

# Awards
Stripe Ledger Engineering Award (2020). ACM ICPC North America regional finalist (2012).
""")
    doc("Documents/Career/Old/Daniel_Reyes_Resume_2019.docx", """
# Daniel Reyes — Resume
Software Engineer · San Francisco, CA

# Experience
Stripe — Software Engineer, Ledger team (2017–present). Built reconciliation jobs for card network settlement files. Wrote the on-call runbook for ledger drift alerts.

Dropbox — Software Engineer, Sync Engine (2013–2017). Rust rewrite of the sync engine; macOS file watching; conflict resolution.

# Education
Princeton University, B.S.E. Computer Science, 2013.

# Skills
Rust, Go, Python, MySQL, Postgres.
""")
    doc("Documents/Career/Cover Letter - Northwind Robotics.docx", """
# Cover Letter — Northwind Robotics
Dear Hiring Committee,

I am applying for the Staff Software Engineer role on the Fleet Platform team. For the past five years at Stripe I have kept a financial ledger correct under enormous load, and I would love to bring that same obsession with correctness to robots moving real boxes in real warehouses.

What excites me most about Northwind is the telemetry problem: thousands of machines, each producing a stream of sensor readings, and operators who need answers in seconds, not minutes. At Dropbox I spent four years on the sync engine, where I learned how to reason about clocks, retries, and partial failure on devices I could not see.

I would welcome the chance to talk.

Sincerely,
Daniel Reyes
""")
    doc("Documents/Career/Offer Letter - Northwind Robotics.pdf", """
# Offer of Employment
Northwind Robotics, Inc. · 1200 Harbor Way, Alameda, CA

Dear Daniel,

We are delighted to offer you the position of Staff Software Engineer, Fleet Platform, reporting to Priya Natarajan, Director of Engineering.

# Compensation
| Item | Amount |
| Base salary | $265,000 per year |
| Sign-on bonus | $40,000, repayable if you leave within 12 months |
| Equity | 60,000 stock options, four-year vesting with a one-year cliff |
| Annual bonus target | 15% of base salary |

# Start date
Your anticipated start date is March 7, 2022. This offer expires on February 11, 2022.

# Benefits
Medical, dental, and vision coverage begins on your first day. You will accrue 20 days of paid time off per year, plus a two-week winter shutdown.
""")
    doc("Documents/Career/performance_review_2023.md", """
# Performance Review 2023 — Daniel Reyes
Reviewer: Priya Natarajan. Rating: Exceeds expectations.

# Highlights
- Telemetry ingest rewrite shipped in Q2; p99 ingest latency fell from 9 s to 400 ms.
- Ran the incident review for the August fleet outage and drove the follow-up fixes.
- Mentored two new graduates; both now own services independently.

# Growth areas
Delegate earlier. Daniel tends to pick up the hardest ticket himself when the team is under pressure, which slows down everyone else's growth. Write design docs before prototypes, not after.

# Promotion
Recommended for Principal Engineer in the 2024 cycle, pending one more cross-team project.
""")
    doc("Documents/Career/references.txt", """
# References
Margaret Liu — Professor of Computer Science, Princeton University. Thesis advisor. mliu@cs.princeton.edu

Tom Alvarez — Engineering Manager, Stripe Ledger. Managed me 2018–2022. tom.alvarez@example.com

Jenny Park — Staff Engineer, Dropbox. Sync engine tech lead. jpark@example.com
""")
    doc("Documents/School/Princeton/Senior Thesis - Lock-Free Hash Tables.pdf", """
# Lock-Free Hash Tables for Multicore Garbage Collectors
Daniel Reyes. Submitted in partial fulfillment of the requirements for the degree of Bachelor of Science in Engineering, Department of Computer Science, Princeton University, May 2013. Advisor: Margaret Liu.

# Abstract
Tracing garbage collectors spend a surprising fraction of their time in a single shared data structure: the table that records which objects have already been forwarded. We present a lock-free open-addressing hash table that uses compare-and-swap on a packed key and state word, and we show that it removes the forwarding table as a scalability bottleneck on a 32-core machine. Pause times in a modified copying collector fall by 41 percent on the DaCapo benchmarks.

# Introduction
When many threads copy live objects concurrently, they must agree on exactly one new address for each object. A lock around the forwarding table serializes them. Fine-grained striped locks help, but contention returns as soon as the heap contains a few very popular objects.

# Results
On 32 threads the lock-free table sustains 210 million lookups per second compared with 38 million for striped locking. Memory overhead is 12 percent because of the larger load-factor headroom we require to keep probe sequences short.
""")
    doc("Documents/School/Princeton/COS 217 TA notes.md", """
# COS 217 — Teaching Assistant Notes (Fall 2012)
# Precept 4: Pointers and memory
Students keep confusing the address of a pointer with the address it holds. Draw boxes and arrows every single time. Do the swap function example before introducing malloc.

# Assignment 3 grading rubric
- Correct symbol table with hash buckets: 40 points
- No memory leaks under valgrind: 20 points
- Style and comments: 10 points
""")


def papers():
    doc("Documents/Papers/Wigner - The Unreasonable Effectiveness of Mathematics in the Natural Sciences.pdf", """
# The Unreasonable Effectiveness of Mathematics in the Natural Sciences
Reading copy with personal annotations. Summary written for a reading group, not the original text.

# The puzzle
The essay asks why mathematical concepts, often invented for purely aesthetic reasons, turn out to describe physical reality with astonishing precision. Complex numbers were a curiosity before they became indispensable to quantum mechanics. The laws of planetary motion fit simple equations to a degree nobody had any right to expect.

# Two miracles
The first miracle is that laws of nature exist at all and can be discovered. The second is that human minds can formulate them in mathematical language. Neither is explained; both are gifts we neither understand nor deserve.

# My notes
Compare with Hamming's follow-up essay and with the later argument about the unreasonable effectiveness of data in machine learning. Discussion question for the group: is the effectiveness selection bias, because we only remember the mathematics that worked?
""")
    doc("Documents/Papers/Hamming - The Unreasonable Effectiveness of Mathematics (notes).md", """
# Hamming on the Unreasonable Effectiveness of Mathematics — notes
Hamming offers partial explanations: we see what we look for, we select the mathematics we use, science answers comparatively few questions, and evolution shaped how we think. He admits none of these fully dissolves the mystery.
""")
    doc("Documents/Papers/Attention Is All You Need - reading notes.md", """
# Attention Is All You Need — reading notes
The transformer drops recurrence entirely and relies on self-attention to relate every token to every other token. Multi-head attention lets the model attend to different representation subspaces at once.

# Why it mattered
Training parallelizes across the sequence, so it trains much faster than LSTMs on GPUs. Positional encodings inject order information because attention itself is permutation invariant.

# Questions
Quadratic cost in sequence length: how do long-context models avoid it? Look at sparse attention and linear attention papers next.
""")
    doc("Documents/Papers/Dynamo - Amazon's Highly Available Key-value Store (summary).pdf", """
# Dynamo: Amazon's Highly Available Key-value Store — summary
Dynamo trades consistency for availability: writes are never rejected, and conflicting versions are reconciled by the application using vector clocks. Consistent hashing with virtual nodes spreads load across the ring. Sloppy quorums and hinted handoff keep the system writable during node failures. Anti-entropy uses Merkle trees to find divergent key ranges cheaply.

# Relevance to the ledger
We cannot accept last-writer-wins for money. Our reconciliation service is the opposite design point: strongly consistent, and allowed to be unavailable for a few seconds.
""")
    doc("Documents/Papers/Raft consensus - study guide.txt", """
# Raft consensus study guide
Leader election: followers become candidates after a randomized election timeout; a candidate needs votes from a majority. Log replication: the leader appends entries and commits once a majority has stored them. Safety: a candidate's log must be at least as up to date as the voter's log. Membership changes use joint consensus.
""")


def finance():
    doc("Documents/Finance/Taxes/2023/W-2 2023 Northwind Robotics.pdf", """
# Form W-2 Wage and Tax Statement 2023
Employer: Northwind Robotics, Inc., 1200 Harbor Way, Alameda, CA. EIN 94-0000000.
Employee: Daniel Reyes.
| Box | Description | Amount |
| 1 | Wages, tips, other compensation | $271,402.18 |
| 2 | Federal income tax withheld | $58,911.40 |
| 16 | State wages (CA) | $271,402.18 |
| 17 | State income tax | $22,730.05 |
""")
    doc("Documents/Finance/Taxes/2023/1099-INT 2023 Ally Bank.pdf", """
# Form 1099-INT Interest Income 2023
Payer: Ally Bank. Recipient: Daniel Reyes.
| Box | Description | Amount |
| 1 | Interest income | $3,284.77 |
| 4 | Federal income tax withheld | $0.00 |
""")
    doc("Documents/Finance/Taxes/2023/Tax return summary 2023.pdf", """
# 2023 Federal Tax Return Summary
Prepared by Harbor Tax Associates for Daniel Reyes and Sam Okafor, married filing jointly.
| Line | Amount |
| Total income | $402,118 |
| Adjusted gross income | $380,618 |
| Total tax | $81,904 |
| Total payments | $85,200 |
| Refund | $3,296 |
The refund will be direct-deposited to the joint checking account ending 4471. Estimated payments for 2024 are not required.
""")
    doc("Documents/Finance/Taxes/2022/Tax return summary 2022.pdf", """
# 2022 Federal Tax Return Summary
Prepared by Harbor Tax Associates for Daniel Reyes and Sam Okafor, married filing jointly.
| Line | Amount |
| Total income | $371,950 |
| Total tax | $76,112 |
| Amount owed | $1,840 |
Payment was due April 18, 2023.
""")
    doc("Documents/Finance/Mortgage pre-approval - Bay Federal.pdf", """
# Mortgage Pre-Approval Letter
Bay Federal Credit Union · April 2, 2024
Borrowers: Daniel Reyes and Sam Okafor.

You are pre-approved for a 30-year fixed-rate mortgage of up to $1,150,000 at an estimated interest rate of 6.375 percent, subject to appraisal and verification of income. This letter is valid for 90 days. A 20 percent down payment is assumed.
""")
    doc("Documents/Finance/budget 2024.md", """
# Household budget 2024
| Category | Monthly |
| Rent | $3,950 |
| Groceries | $1,100 |
| Utilities and internet | $310 |
| Dog (Biscuit): food, insurance, walker | $420 |
| Savings for house down payment | $6,000 |
| Eating out | $650 |
Goal: $230,000 saved for the down payment by December. Cancel the unused climbing gym membership.
""")
    doc("Documents/Finance/Car/Honda Civic service record.txt", """
# 2018 Honda Civic — service record
2023-02-14 Oil change and tire rotation at 48,200 miles. Oakland Honda.
2023-09-30 Replaced front brake pads and rotors, $612.
2024-03-11 60,000 mile service: transmission fluid, spark plugs, cabin air filter. $890.
Next oil change due at 66,000 miles.
""")
    doc("Documents/Finance/Car/Auto insurance card - Geico.pdf", """
# Geico Auto Insurance ID Card
Policy number 4421-88-1930. Insured: Daniel Reyes, Sam Okafor. Vehicle: 2018 Honda Civic EX, VIN 2HGFC2F79JH000000. Effective 06/01/2024 to 12/01/2024.
""")


def home():
    doc("Documents/Home/Lease agreement - 4120 Linden St.pdf", """
# Residential Lease Agreement
Premises: 4120 Linden Street, Apartment 3, Oakland, CA 94608.
Landlord: Linden Property Group LLC. Tenants: Daniel Reyes and Sam Okafor.

# Term
The lease begins on August 1, 2021 and continues month to month after July 31, 2022.

# Rent and deposit
Monthly rent is $3,950, due on the first of each month. A late fee of $75 applies after the fifth. The security deposit is $5,925 and will be returned within 21 days of move-out, less itemized deductions.

# Termination and notice
Either party may end the tenancy with at least 60 days' written notice once the initial term has ended. Notice must be delivered by email and by post to the landlord's office.

# Pets
One dog under 50 pounds is permitted with an additional pet deposit of $500.
""")
    doc("Documents/Home/Renters insurance policy - Lemonade.pdf", """
# Renters Insurance Policy Declarations
Lemonade Insurance Company. Policy LR-5521-0098. Insured location: 4120 Linden Street, Apt 3, Oakland.
| Coverage | Limit |
| Personal property | $60,000 |
| Loss of use | $18,000 |
| Personal liability | $300,000 |
| Deductible | $500 |

# Exclusions
This policy does not cover damage caused by flood, surface water, or earthquake. Flood coverage must be purchased separately through the National Flood Insurance Program. Mold is covered only when it results from a covered water leak.
""")
    doc("Documents/Home/Manuals/Bosch washing machine manual.pdf", """
# Bosch Serie 6 Washing Machine — Quick Manual
# Error codes
| Code | Meaning | What to do |
| E18 | Drain pump blocked | Clean the pump filter behind the lower front panel |
| E21 | Motor fault or drum blocked | Remove the load, check for stuck items, restart |
| E23 | Water in base tray | Turn off the water tap and call service |

# Cleaning the drum
Run the drum clean program once a month at 90 degrees with no laundry inside. Leave the door ajar after washing to prevent smells.
""")
    doc("Documents/Home/Manuals/Nest thermostat setup.txt", """
# Nest thermostat setup
Wiring: Rh red, W1 white, G green, Y1 yellow, C blue. The old thermostat had no C wire so we used the Nest power connector at the furnace. Eco temperatures: 62°F heating, 80°F cooling.
""")
    doc("Documents/Home/Moving checklist.md", """
# Moving checklist
- Give 60 days notice to Linden Property Group
- Book movers at least four weeks ahead
- Forward mail with USPS
- Update address with the DMV, bank, and Geico
- Transfer PG&E and internet service
- Schedule Biscuit's vet records transfer
""")


def health():
    doc("Documents/Health/Knee rehab plan - Bayview Physical Therapy.docx", """
# Knee Rehabilitation Plan
Patient: Daniel Reyes. Diagnosis: partial ACL tear, right knee, after a pickup basketball injury in January 2024. Therapist: Alicia Gomez, DPT.

# Phase 1 (weeks 1–4)
Goal: reduce swelling and restore full extension. Quad sets, heel slides, straight leg raises, three sets of fifteen, twice daily. Ice for twenty minutes after exercises.

# Phase 2 (weeks 5–10)
Stationary bike with no resistance, mini squats, step-ups, and single-leg balance. Begin walking without the brace when there is no limp.

# Phase 3 (weeks 11–16)
Light jogging on a treadmill, lateral shuffles, and hamstring strengthening. Return to basketball only after passing the hop test.
""")
    doc("Documents/Health/Blood test results 2024-05.pdf", """
# Laboratory Report — Comprehensive Metabolic and Lipid Panel
Patient: Daniel Reyes. Collected May 14, 2024. Ordering physician: Dr. Hannah Lee.
| Test | Result | Reference range |
| Total cholesterol | 224 mg/dL | under 200 |
| LDL cholesterol | 151 mg/dL | under 100 |
| HDL cholesterol | 48 mg/dL | over 40 |
| Triglycerides | 126 mg/dL | under 150 |
| Fasting glucose | 92 mg/dL | 70–99 |
Comment: LDL is elevated. Recommend dietary changes and recheck in six months.
""")
    doc("Documents/Health/Vaccination record.pdf", """
# Immunization Record — Daniel Reyes
| Vaccine | Date |
| Tetanus, diphtheria, pertussis (Tdap) | 2019-08-02 |
| Hepatitis A, dose 2 | 2016-04-11 |
| Japanese encephalitis | not received |
| COVID-19 updated booster | 2023-10-20 |
| Influenza | 2023-10-20 |
""")
    doc("Documents/Health/Biscuit vet records.txt", """
# Biscuit — veterinary records
Breed: corgi mix. Born 2020-05. Microchip 985112000000000.
2024-02-08 Annual exam at Rockridge Animal Hospital. Rabies vaccine renewed (3 year). Weight 27 lb.
2024-06-19 Ate part of a sock. Induced vomiting, no surgery needed. $340.
""")


def travel():
    doc("Documents/Travel/Japan 2024/Japan itinerary.md", """
# Japan — October 2024 itinerary
# Tokyo (Oct 3–7)
Stay at the Hotel Gracery in Shinjuku. Day trip to Kamakura for the Great Buddha. TeamLab Planets tickets booked for Oct 5 at 10:00.

# Kyoto (Oct 8–12)
Two nights at Ryokan Yachiyo near Nanzen-ji with kaiseki dinner included. Go to Fushimi Inari at sunrise to avoid crowds. Arashiyama bamboo grove and the monkey park on Oct 10.

# Osaka (Oct 13–14)
Street food in Dotonbori. Fly home from Kansai on Oct 15.

# Transport
Seven-day JR Pass activated in Kyoto on Oct 8, covering the shinkansen to Osaka and back to Tokyo if needed. Suica card loaded on our phones.
""")
    doc("Documents/Travel/Japan 2024/Flight confirmation SFO-NRT.pdf", """
# Flight Confirmation — United Airlines
Confirmation code: K7Q2ZP. Passengers: Daniel Reyes, Sam Okafor.
| Flight | Route | Date | Depart | Arrive |
| UA 837 | San Francisco SFO to Tokyo Narita NRT | Oct 2, 2024 | 11:05 | 15:20 +1 |
| UA 34 | Osaka Kansai KIX to San Francisco SFO | Oct 15, 2024 | 17:10 | 10:45 |
Seats 31A and 31B. Two checked bags included.
""")
    doc("Documents/Travel/Lisbon trip ideas.md", """
# Lisbon trip ideas
Pastéis de nata at Manteigaria, not the touristy place. Tram 28 early in the morning. Day trip to Sintra for Pena Palace. Fado night in Alfama. Sam wants to see the Gulbenkian museum.
""")
    doc("Documents/Travel/Passport renewal checklist.txt", """
# Passport renewal checklist
Form DS-82 for renewal by mail. Two-by-two inch photo, no glasses. Include the old passport. Fee $130 by check payable to U.S. Department of State. Expedited service adds $60 and takes two to three weeks. My passport expires March 2025, so renew before the Japan trip.
""")


def recipes():
    doc("Documents/Recipes/Sourdough.md", """
# Sourdough country loaf
Feed the starter the night before with equal weights of flour and water. It is ready when it doubles and a spoonful floats.

# Dough
| Ingredient | Amount |
| Bread flour | 450 g |
| Whole wheat flour | 50 g |
| Water | 375 g |
| Starter | 100 g |
| Salt | 10 g |
Autolyse for one hour, add the starter and salt, then do four sets of stretch and folds thirty minutes apart. Bulk ferment until the dough has grown by about half. Shape, cold proof overnight in the fridge, and bake in a Dutch oven at 250°C for 20 minutes covered and 25 minutes uncovered.
""")
    doc("Documents/Recipes/Lola's chicken adobo.txt", """
# Lola's chicken adobo
Two pounds of chicken thighs, half a cup of cane vinegar, a third of a cup of soy sauce, a whole head of garlic smashed, three bay leaves, and a tablespoon of whole black peppercorns. Marinate for an hour. Simmer covered for thirty minutes, then uncovered until the sauce reduces and the chicken starts to fry in its own fat. Do not stir after adding the vinegar until it boils, or it tastes raw.
""")
    doc("Documents/Recipes/Banana bread.docx", """
# Banana bread
Three very ripe bananas, a third of a cup of melted butter, three quarters of a cup of brown sugar, one egg, a teaspoon of baking soda, a pinch of salt, and one and a half cups of flour. Bake at 350°F for 55 to 60 minutes. Add walnuts if Sam isn't eating it.
""")
    doc("Documents/Recipes/Tonkotsu ramen broth.md", """
# Tonkotsu ramen broth
Blanch pork trotters and neck bones, scrub them clean, then boil hard for twelve hours, topping up with water. The rolling boil is what emulsifies the fat and makes the broth milky. Season the bowl with a shio tare rather than the broth itself.
""")


def notes():
    doc("Documents/Notes/Book notes - Thinking, Fast and Slow.md", """
# Thinking, Fast and Slow — notes
System 1 is fast, automatic, and intuitive. System 2 is slow, effortful, and lazy. Most judgments are System 1 answering an easier question than the one asked.

# Ideas I want to remember
- Anchoring: the first number you hear biases every estimate after it. Matters in salary negotiations.
- Loss aversion: losses hurt about twice as much as equivalent gains.
- The planning fallacy: projects take longer than planned because we ignore base rates. Use reference-class forecasting for project estimates.
""")
    doc("Documents/Notes/Gift ideas.txt", """
# Gift ideas
Sam: the Japanese knife sharpening class in Berkeley, a nice linen apron, the Kinfolk table book. Mom: a framed print of the old house in Cebu. Dad: noise-cancelling headphones for his flights. Biscuit: a new rope toy (he destroyed the last one).
""")
    doc("Documents/Notes/Wedding toast for Marcus.docx", """
# Toast for Marcus and Elena
I met Marcus on the first day of freshman year at Princeton, when he knocked on my door in Blair Hall and asked to borrow a fan. He never returned the fan. He did, however, become my best friend.

Elena, you are the only person I have ever seen beat Marcus at chess, and you did it while explaining the rules of cricket to his grandmother. Please raise your glasses to Marcus and Elena.
""")
    doc("Documents/Notes/Incident review - August fleet outage.md", """
# Incident review: August 14 fleet telemetry outage
# Summary
For 47 minutes, robots in the Reno and Tracy warehouses stopped reporting position. Operators could not see where robots were and paused picking.

# Root cause
A certificate on the telemetry gateway expired. The renewal job had been failing silently for three weeks because its alert routed to a deleted Slack channel.

# Action items
- Alert on certificates expiring within 21 days (owner: Daniel)
- Audit alert routing for deleted channels (owner: Wei)
- Add a gateway health check to the operator dashboard (owner: Fatima)
""")
    doc("Documents/Notes/Design doc - telemetry ingest v2.md", """
# Design doc: telemetry ingest v2
# Problem
The current pipeline fans each robot message out to six Kafka topics. End-to-end p99 latency is nine seconds and costs are growing linearly with the fleet.

# Proposal
Write every message once to a partitioned write-ahead log keyed by robot ID. Consumers read the log directly. Compaction keeps the latest state per robot for the dashboard.

# Alternatives considered
Keep Kafka and add more partitions; this reduces latency but not cost. Use a time-series database directly; rejected because replay is required for the simulation team.
""")


MEETING_TOPICS = [
    ("Platform sync", "Agreed to freeze the gateway API until the v2 ingest migration finishes. Wei will own the rollback plan."),
    ("Platform sync", "Discussed on-call load: 34 pages last week, mostly flapping disk alerts. Fatima will tune thresholds."),
    ("1-1 Priya", "Priya wants a written proposal for the cross-team simulation project before the promotion packet is due."),
    ("Hiring debrief", "Strong hire for the backend candidate from Shopify; weak on system design but excellent debugging."),
    ("Planning Q3", "Q3 priorities: finish ingest v2, cut storage cost by 30 percent, and ship the fleet heatmap."),
    ("Vendor call - Datadog", "Renewal quote is up 22 percent. Ask for a three-year commitment discount or evaluate Grafana Cloud."),
    ("Platform sync", "The Tracy warehouse wants position updates every 200 milliseconds instead of every second."),
    ("Architecture review", "Approved the move from JSON to protobuf for robot messages; expect a 60 percent bandwidth reduction."),
    ("1-1 Wei", "Wei is interested in leading the simulation replay work. Pair him with the sim team for two weeks."),
    ("Offsite planning", "Team offsite in Santa Cruz on September 19. Fatima is booking the house; budget $4,000."),
    ("Platform sync", "Postmortem follow-ups from August: certificate alerting is done, alert routing audit 80 percent done."),
    ("Security review", "Robots authenticate with long-lived tokens. Move to short-lived mTLS certificates issued by Vault."),
]


def meetings():
    start = date(2024, 3, 4)
    for i, (topic, body) in enumerate(MEETING_TOPICS):
        day = start + timedelta(weeks=i * 2)
        doc(f"Documents/Notes/Meetings/{day.isoformat()} {topic}.md", f"""
# {topic} — {day.strftime('%B %-d, %Y')}
Attendees: Daniel, Priya, Wei, Fatima.

{body}

# Action items
- Daniel to send notes to the team channel
""")


def statements():
    rng = random.Random(7)
    merchants = ["Berkeley Bowl", "PG&E", "Comcast Xfinity", "Trader Joe's", "Blue Bottle Coffee", "Lyft",
                 "Amazon", "Rockridge Animal Hospital", "Chevron", "Philz Coffee", "REI", "Safeway"]
    for month in range(1, 7):
        rows = [["Date", "Description", "Amount"]]
        rows.append([f"2024-{month:02d}-01", "Rent - Linden Property Group", "-$3,950.00"])
        rows.append([f"2024-{month:02d}-15", "Payroll - Northwind Robotics", "+$7,812.44"])
        for _ in range(8):
            rows.append([f"2024-{month:02d}-{rng.randint(2, 28):02d}", rng.choice(merchants), f"-${rng.uniform(4, 240):,.2f}"])
        table = "\n".join("| " + " | ".join(r) + " |" for r in rows)
        doc(f"Documents/Finance/Statements/Chase checking statement 2024-{month:02d}.pdf", f"""
# Chase Total Checking Statement
Account ending 4471 · Daniel Reyes and Sam Okafor · Statement period {date(2024, month, 1).strftime('%B %Y')}

{table}
""")


def invoices():
    rng = random.Random(11)
    clients = [("Lumen Health", "API rate-limiting review"), ("Fernwood Coffee", "Point-of-sale outage investigation"),
               ("Okafor Studio", "Website hosting migration"), ("Tidewater Labs", "Postgres performance audit")]
    for n in range(1, 9):
        client, work = clients[n % len(clients)]
        hours = rng.randint(6, 30)
        doc(f"Documents/Freelance/Invoices/Invoice {2024000 + n} - {client}.pdf", f"""
# Invoice {2024000 + n}
Daniel Reyes Consulting · Oakland, CA
Bill to: {client}

| Description | Hours | Rate | Total |
| {work} | {hours} | $225 | ${hours * 225:,} |

Payment due within 30 days by ACH transfer.
""")
    doc("Downloads/receipt_apple_store_macbook.pdf", """
# Apple Store Receipt
Apple Fourth Street, Berkeley · Order W8823341
MacBook Pro 14-inch, M3 Pro, 36GB memory, 1TB SSD, Space Black. $2,599.00. AppleCare+ for 3 years, $279.00. Total with tax $3,124.53. Paid with Visa ending 1188.
""")
    doc("Downloads/Comcast_bill_June_2024.pdf", """
# Xfinity Monthly Bill — June 2024
Internet Gigabit Extra, $95.00. Equipment rental (xFi Gateway), $15.00. Total due $110.00 on June 28, 2024. Autopay is on.
""")


def projects():
    raw("Projects/weather-cli/README.md", "# weather-cli\n\nA tiny command line tool that prints the forecast for Oakland using the National Weather Service API.\n\n    python weather.py --days 3\n")
    raw("Projects/weather-cli/weather.py", '''"""Print a short forecast from the National Weather Service API."""
import argparse
import json
import urllib.request

POINT = "https://api.weather.gov/points/37.8044,-122.2712"


def forecast(days: int) -> list[str]:
    with urllib.request.urlopen(POINT) as r:
        url = json.load(r)["properties"]["forecast"]
    with urllib.request.urlopen(url) as r:
        periods = json.load(r)["properties"]["periods"]
    return [f"{p['name']}: {p['shortForecast']}, {p['temperature']}°{p['temperatureUnit']}" for p in periods[: days * 2]]


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--days", type=int, default=2)
    print("\\n".join(forecast(parser.parse_args().days)))
''')
    raw("Projects/weather-cli/test_weather.py", "def test_placeholder():\n    assert 1 + 1 == 2\n")
    raw("Projects/ledger-recon-talk/outline.md", "# Talk outline: Reconciling 30 million transactions a day\n\n1. Why double-entry bookkeeping is a distributed systems problem\n2. Drift detection with windowed sums\n3. What we got wrong: retries that created duplicate entries\n4. Idempotency keys everywhere\n")
    raw("Projects/advent-of-code-2023/day01.py", "import sys\n\ndigits = [next(c for c in line if c.isdigit()) + next(c for c in reversed(line) if c.isdigit()) for line in sys.stdin]\nprint(sum(int(d) for d in digits))\n")
    raw("Projects/advent-of-code-2023/day02.py", "import sys\n\nLIMITS = {'red': 12, 'green': 13, 'blue': 14}\n# Sum the IDs of games possible with the cube limits.\n")
    raw("Projects/advent-of-code-2023/README.md", "# Advent of Code 2023\n\nMy solutions in Python. Gave up on day 17 (the crucible pathfinding one).\n")
    raw("Projects/hashtable-c/hashtable.c", "/* Open-addressing hash table with linear probing, written to revisit my senior thesis. */\n#include <stdlib.h>\n#include \"hashtable.h\"\n\nstatic size_t probe(const table *t, uint64_t key) {\n    size_t i = key & (t->cap - 1);\n    while (t->keys[i] && t->keys[i] != key) i = (i + 1) & (t->cap - 1);\n    return i;\n}\n")
    raw("Projects/hashtable-c/hashtable.h", "#include <stdint.h>\n#include <stddef.h>\n\ntypedef struct { uint64_t *keys; void **vals; size_t cap; } table;\n")
    raw("Projects/blog/posts/2023-11-why-i-like-boring-tech.md", "# Why I like boring technology\n\nPostgres, cron, and a well-written runbook have paged me less than every clever system I have built. Novelty is a budget; spend it where it buys you something.\n")
    raw("Projects/blog/posts/2024-02-learning-to-delegate.md", "# Learning to delegate\n\nMy manager told me I grab the hardest ticket whenever we are under pressure. She was right. This is what I changed.\n")


def clutter():
    tiny_jpeg = bytes.fromhex("ffd8ffe000104a46494600010100000100010000ffd9")
    tiny_png = bytes.fromhex("89504e470d0a1a0a0000000d4948445200000001000000010806000000")
    for i, stamp in enumerate(["2024-05-02 at 10.14.33", "2024-06-18 at 21.02.07", "2024-07-01 at 09.45.10"]):
        raw(f"Desktop/Screenshot {stamp}.png", tiny_png)
    for n in [4521, 4522, 4588, 4601, 4710, 4711, 4712, 5003]:
        raw(f"Pictures/Japan 2024/IMG_{n}.jpg", tiny_jpeg)
    raw("Pictures/Biscuit/biscuit_birthday.jpg", tiny_jpeg)
    raw("Pictures/Biscuit/biscuit_beach.jpg", tiny_jpeg)
    raw("Downloads/zoom_installer.pkg", b"\0" * 32)
    raw("Downloads/Archive (2).zip", b"PK\x05\x06" + b"\0" * 18)
    raw("Downloads/statement_export.csv", "date,description,amount\n2024-06-01,Rent,-3950.00\n")
    raw("Downloads/untitled folder/notes.txt", "call the plumber about the kitchen sink\n")
    raw("Desktop/todo.txt", "- renew passport\n- book Kyoto ryokan\n- send invoice to Tidewater\n- vet appointment for Biscuit\n")
    raw("Desktop/Untitled.txt", "wifi password for the cabin: pinecone-4417\n")
    raw("Music/Playlists/road trip.m3u", "#EXTM3U\nFleetwood Mac - Dreams.mp3\n")
    for app in ["Safari", "Visual Studio Code", "Spotify", "Notion", "Slack", "Calculator", "1Password", "Zoom"]:
        raw(f"Applications/{app}.app/Contents/Info.plist",
            f'<?xml version="1.0" encoding="UTF-8"?>\n<plist version="1.0"><dict><key>CFBundleName</key><string>{app}</string></dict></plist>\n')


def main() -> None:
    if ROOT.exists():
        shutil.rmtree(ROOT)
    for build in (career, papers, finance, home, health, travel, recipes, notes, meetings, statements, invoices, projects, clutter):
        build()
    files = [p for p in ROOT.rglob("*") if p.is_file()]
    print(f"wrote {len(files)} files to {ROOT}")


if __name__ == "__main__":
    main()
