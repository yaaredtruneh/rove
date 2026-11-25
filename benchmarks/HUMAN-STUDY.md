# T8: known-file study protocol (prepared, not yet collected)

This study is necessary for a product-level claim about helping people find their
own files. BEIR scores cannot substitute for it. No personal directories are indexed
by setup, and no participant data is uploaded.

1. Recruit intended users. Pilot with 5 participants; size the final study from the
   paired effect/variance rather than claiming that a fixed small sample is enough.
2. Participants explicitly select downloaded local files they already know. Alternatively,
   use a separately curated public collection that participants have had time to learn.
3. An independent task author writes memory-based queries, acceptable file IDs, and
   supporting evidence. Include exact names, entities, paraphrases, vague topics,
   versions, distractors, and genuinely absent targets. Allow multiple acceptable files.
4. Hold out the test labels. Do not tune model/chunks/fusion on final study tasks.
5. Counterbalance tool order and use matched task variants to avoid location-learning.
   Compare current workflows honestly: Rove is a CLI today, not a completed launcher.
   Separate backend evaluation with a neutral presentation from native-UI user timing.
6. Predeclare task deadlines after the pilot (e.g. 60 seconds). Include timeouts and
   failures; never compute a flattering completion time using only successful trials.
7. Record success, completion time, reformulations, documents opened, and wrong versions.
   Bootstrap at participant level for user-time comparisons. Repeated tasks from one
   participant are not independent participants. Publish aggregate results only.

Proposed gates, to freeze before final collection: +10 percentage points Success@3
on semantic/memory queries versus the strongest baseline, 2x lower median task time
with failures reported, no material exact-lookup regression. These are hypotheses,
not achieved results. Public benchmark bootstrap intervals are exploratory per-corpus
comparisons, with no multiple-comparison correction; do not call every positive number
statistically significant across the suite.

Templates: human-tasks.csv and human-trials.csv. They contain headers only; setup does
not invent independent user queries or participants.
