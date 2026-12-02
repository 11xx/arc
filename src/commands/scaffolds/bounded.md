+++
required = ["Ledger", "Siblings", "Scope", "Out of scope", "Acceptance"]
siblings = "enforce"
+++

> Bounded-plan slice brief. The body must supply each required section
> (`## Ledger`, `## Siblings`, `## Scope`, `## Out of scope`, `## Acceptance`)
> with substantive content; empty or comment-only sections are refused.
>
> - **Ledger**: IDs and sources this slice answers (plan artifact and slice,
>   journal artifacts, findings, issues, or prior decisions).
> - **Siblings**: Peer sites checked by searching and reading the tree
>   (callers, parallel paths, schemas, help/guide surfaces, tests), declared in
>   one fenced `siblings` block (```` ```siblings ````) using `changed PATH`,
>   `unaffected PATH -- REASON`, or `deferred PATH -> SERIES:ITEM` (or
>   `PROJECT::SERIES:ITEM`).
> - **Scope**: Exact deliverables — files, surfaces, contracts, and behavior —
>   this slice produces and nothing beyond them.
> - **Out of scope**: Explicit exclusions and adjacent work deliberately left
>   untouched in this slice.
> - **Acceptance**: Offline acceptance probes (failing at base, passing at
>   head), affected area test suites, and required gates.

{{body}}
