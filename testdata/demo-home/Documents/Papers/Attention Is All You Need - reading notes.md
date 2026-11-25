# Attention Is All You Need — reading notes

The transformer drops recurrence entirely and relies on self-attention to relate every token to every other token. Multi-head attention lets the model attend to different representation subspaces at once.

## Why it mattered

Training parallelizes across the sequence, so it trains much faster than LSTMs on GPUs. Positional encodings inject order information because attention itself is permutation invariant.

## Questions

Quadratic cost in sequence length: how do long-context models avoid it? Look at sparse attention and linear attention papers next.
