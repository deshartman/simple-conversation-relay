# Deviations from the recorded behaviour

Phase 8 deviations (plan section 9) that the recordings predate. No recording was edited or regenerated for any of them.

| Fixtures | Deviation | Handling |
|---|---|---|
| Every scenario that POSTs `/conversation` or `/updateResponseService` (families `anthropic`, `openai`, `auth`, `routes`, `http_bot`) | Both routes now need `Authorization: Bearer <OUTBOUND_API_KEY>` when the key is set (section 9.1, 9.2). The harness sets the key for every scenario and the recorded requests carry no header. | `tests/support/runner.rs` adds `Authorization: Bearer fake-outbound-key` to these two routes' steps when the scenario sets none. Recorded responses are unchanged and still match. |
| `auth_unguarded_conversation_no_signature`, `auth_unguarded_update_no_signature` | They still prove there is no Twilio signature guard; the bearer is the new guard. | Same header injection. |
| (none) | `/conversation` 30 min idle TTL, LLM idle timeout 20 s, server-delay cap 2 s, OpenAI headers timeout 30 s (section 9.10, 9.11) | No recording crosses these limits (all run in milliseconds, none has a `retry-after` above 2 s), so none needed an edit. New cases are in `tests/deviations.rs`. |
