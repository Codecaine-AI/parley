# Frozen MiniLM rolling cleanup

Run `python scripts/cleanup_export.py` in the cleanup training environment with
ONNX and ONNX Runtime. It writes `cleanup.onnx`, `cleanup.int8.onnx` and
`tokenizer.json` to `~/data/personal-asr/run/cleanup/v1/export/`.
Both graphs use opset 17 and share one encoder between two heads.
The smaller graph uses dynamic, per-channel weight quantization.
Run `python scripts/cleanup_parity.py` from the repo root for the frozen
dev and assess2 replay. Use the CPU provider and one thread.
Load time includes the tokenizer and weights after imports. Unit times
exclude the first call, JSON, the guard and seam repair. PyTorch prepares
the six timing and context features per take before timing.

## Window and tensors

End a unit at 25 words, before a gap of at least 0.5 seconds, or at take end.
Join up to two prior raw units, the current unit and one next raw unit.
Concatenate word arrays with no separators. Keep original punctuation and case.
Reset at each take. All indices start at zero.

Encode the window with tokenizer.json in pretokenized mode without special
tokens or truncation. Group pieces by original word ID. Use UNK (100) for
empty groups. Pack whole words left to right into chunks of up to 510 pieces.
Reject any single word longer than that. Add CLS (101) and SEP (102) to each
chunk. Skip chunks without current words. Run one unpadded chunk at a time.

| Name      | Type and shape | Meaning                                                              |
| --------- | -------------- | -------------------------------------------------------------------- |
| ids       | int64 [1,T]    | T ≤ 512 including CLS and SEP. The graph masks ID 0.                 |
| positions | int64 [N]      | First piece index of each current word, including CLS in the count   |
| features  | float32 [N,14] | One unscaled row per current word, in word order                     |
| scores    | float32 [N,2]  | Independent sigmoid probabilities for deletion and break before word |

Concatenate output rows in chunk order. Compute features over the full window.
A key is the lowercase word with characters `.,;:!?"“”` stripped from both
ends, then curly apostrophes (’) replaced with straight ones. Booleans are
0 or 1. Missing neighbors fail comparisons. The graph scales columns 1–8 by
3 and columns 9–14 by 4. Supply these values in order.

1. Word ends in a comma.
2. Word ends in `-`, `...` or `…`.
3. First character is uppercase.
4. Previous raw word ends in a comma.
5. Key appears among the next eight keys.
6. Next key equals this key.
7. Key is uh, um, er, erm or uhm.
8. Key is like.
9. Gap in seconds from previous word end to this start, clamped to [0,2]. Use zero at take start.
10. Gap is at least 0.5 seconds.
11. Previous raw word ends in a period, question mark or exclamation mark.
12. Raw word index in the take divided by 50, capped at 1.
13. Key is okay, so, also, now, anyway or alright.
14. Key is and, followed by the exact raw word `then`.

## Frozen decisions

Delete at score ≥ 0.9784085750579834. Merge adjacent indices into half-open
ranges relative to the current unit. Full replay passes all deletion scores
to the scored-like-2 guard (wide enabled, like score ≥ 0.95) and repairs seams
in TypeScript. The like cutoff controls the guard only.

After repair, consider the first retained word of each unit and each retained
word after a retained word ending in `.`, `?` or `!`. Break before a candidate
at score ≥ 0.8 after at least 10 retained words in this paragraph.
Reset the count before counting the candidate. Keep source indices for scores.
Compare exact break positions for replay.

## Model-only JSON lines

Run `python scripts/cleanup_onnx.py PATH/cleanup.onnx` with numpy, tokenizers
and onnxruntime. Put tokenizer.json beside the graph. Send one unit per line.

```json
{
  "window": [["Earlier.", "So", "now.", "Next."], 1, 2],
  "offset": 12,
  "pauses": [0.7, 0.1],
  "since": 11
}
```

Window fields are words, prior word count and current word count.
Offset is the current unit's first raw index in the take. Pauses cover only
current words. Since counts retained words since the last break before this
unit. The caller supplies this state. The client uses raw model cuts without
guard or repair and reports whether any break occurs in this unit.
Use the score tensor for individual break positions.

The legacy input is just the window array. It reproduces the serve protocol
with paragraph disabled because the deletion checkpoint has no paragraph
selection. The client omits the greeting and empty corrections list.
Both formats return one object such as `{"delete":[[0,1]],"paragraph":false}`.
