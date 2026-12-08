# node-golden

Generates the golden fixtures in `tests/fixtures/` by running twilio-node 6.4.0 offline.
Fixture generation only: Node is never a runtime or CI dependency of the crate.

    npm ci
    node generate.cjs                # all
    node generate.cjs twiml          # or: form | signature | differential

Sockets and DNS are blocked in `common.cjs`; only fake credentials are used. Each fixture `.json`
records its generator versions. Re-run when bumping twilio-node and review the diff.
