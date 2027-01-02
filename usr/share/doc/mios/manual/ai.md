<!-- AI-hint: Manual pages distilled from the source comments of ai, sanitized, each passage anchored to the comment it came from. -->

# ai

### Autonomous Self-Healing Code Remediation Agent (task_326 /...

Autonomous Self-Healing Code Remediation Agent (task_326 / task_2559)

Listens for and detects systemd unit failure events, harvests recent journald error logs,
formulates structured root cause diagnoses, enforces circuit breaker rate limiting
(max 3 restarts / 15m), strictly protects immutable `/usr` partitions (Architectural Law 1),
applies safe `/etc` configuration patches and `/var` repairs, and logs RCA records
to `/var/log/mios/self-heal.log`.

<!-- mios-src:729c98cd7e63 from usr/libexec/mios/ai/self_heal.py:4-12 -->

### Enforces Architectural Law 1 (USR-OVER-ETC) & bootc...

Enforces Architectural Law 1 (USR-OVER-ETC) & bootc immutability.
    Strictly forbids modifications to /usr and ensures all mutations are
    scoped to /etc overrides, /var runtime storage, or transient /tmp paths.

<!-- mios-src:4a3daad55758 from usr/libexec/mios/ai/self_heal.py:191-195 -->

### Formulates structured root cause diagnosis from failure...

Formulates structured root cause diagnosis from failure event and journal logs.

<!-- mios-src:5a5c0476a80a from usr/libexec/mios/ai/self_heal.py:351-353 -->

### Synthetic Training Q&A Data Pipeline (task_327 / task_2560)...

Synthetic Training Q&A Data Pipeline (task_327 / task_2560)

Harvests architectural chapters, user guides, manual pages, and ADRs from `/usr/share/doc/mios/`
and `field/`, performs hierarchical markdown parsing with context preservation, synthesizes
multi-turn reasoning and domain-specific Q&A pairs for `mios-opencode` fine-tuning,
enforces secret/token redaction (Rule 14), and emits JSONL datasets to `/var/lib/mios/ai/dataset/`.

<!-- mios-src:33fe7e6e8b1a from usr/libexec/mios/ai/synthetic_qa.py:4-11 -->

### streaming_llm.py — task_699 WS-AI StreamingLLM attention sink...

streaming_llm.py — task_699 WS-AI
StreamingLLM attention sink pinner and rolling KV eviction manager in llama-swap.

Pins initial attention sink tokens (positions 0..3) permanently while maintaining
a rolling FIFO circular buffer for positions >= 4, bounding memory consumption
and enabling perpetual infinite generation with zero OOM crashes.

<!-- mios-src:dcec017579a0 from usr/lib/mios/ai/streaming_llm.py:4-11 -->

### Eviction is per-token on an infinite generation, so it has...

Eviction is per-token on an infinite generation, so it has to be O(1).
A list evicts the head in O(n) -- at a 32k window that is a 32k-element
memmove for every single token. A bounded deque pops the head in O(1),
and its maxlen makes the window a property of the structure rather than
of the one call site that remembers to trim.

<!-- mios-src:1357f284086c from usr/lib/mios/ai/streaming_llm.py:35-39 -->

### Model per host

`mios-gen model-tier` picks each lane's model for the host from `[[llamacpp.tiers.*]]` (chapter 10, "Model tiers").

### Synthetic Training Q&A Data Pipeline (task_327 / task_2560)...

Synthetic Training Q&A Data Pipeline (task_327 / task_2560)

Harvests architectural chapters, user guides, manual pages, and ADRs from `/usr/share/doc/mios/`
including its `adr/` records, performs hierarchical markdown parsing with context preservation, synthesizes
multi-turn reasoning and domain-specific Q&A pairs for `mios-opencode` fine-tuning,
enforces secret/token redaction (Rule 14), and emits JSONL datasets to `/var/lib/mios/ai/dataset/`.

<!-- mios-src:27a8e4e1bc88 from usr/libexec/mios/ai/synthetic_qa.py:4-11 -->
