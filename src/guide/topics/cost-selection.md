  - `arc run cost show` selects the union of its positional targets, change ids
    and journal artifacts mixed, and its range selectors, and the union
    counts each session once. `--tag <t>`, repeatable with every tag
    required, selects each change carrying it as `begin --tag` and `arc metadata
    --tag` record it. `--footprint <harness:id>` selects each change and
    journal item that session was bound to or dispatched, and each change
    with an event of any kind that names it, as its session or its
    `--on-behalf-of` subject: the work its membership holds, so a session
    counted whole in a change view is counted whole beside them. It shows
    its whole figure beside them. A native child is named by its
    measured key, `claude:<parent>::<agent>`, and selects the work its
    bindings name; a child key no binding records is refused. `--since` and `--until` select each
    change with a ledger event, or a run dispatched or ended for it, in the
    window; the window selects work items only, and a session is divided by
    its spans, never by the window's edges. `--all` selects every change in this ledger. Each selected
    target keeps its own selection rules; a change whose state cannot be
    read for a tag is a selection gap, and a range that selects nothing
    refuses.
    Text output is a table, one row per session: its agent
    (`harness:model#effort`, from the bound dispatches' routes when each
    names one coordinate, else the models its own events carry and the
    subjects recorded on its behalf declare, else the one
    model its recording says served it, effort unnamed when it served
    several; the harness alone when none
    establishes a single model; a coordinate that carries the row's harness
    as a prefix, such as a route `claude:claude-opus-5-5#medium`, names it
    once; one whose prefix names another harness tapes reads establishes
    none and is shown beside the agent with its source, as in
    `claude:claude-opus-5-5 (route codex:gpt-6.1-sol#high)`, and in
    `agent_conflict`), roles (impl, review, orch, integ, non-acting), the shortest
    session id prefix of at least eight characters no other row
    shares, runs and spans, the disjoint token total, the money columns, and a
    status: `complete`, `subtotal`, `split ×N` (divided among N work items,
    its share in the total), `shared ×N` (undivided and outside the total),
    `live`, `unmeasured` or `withheld`. With a price table the money columns
    are the list-price estimate, then the harness-written estimate; without
    one the harness-written estimate alone, and a footer line says how to
    install a table. Footer rows hold the total, which is the union figure
    with its status and a row per accounting partition when it spans several;
    the `total with estimates` row when a participant's estimate touches it;
    with `--allocate`, the allocated total beside it; the `unattributed
    shared` row with everything of each session outside the total, its
    unattributed part and its shares of items the view does not select
    (`unselected item`), and one line per session naming its reasons; and a line counting the qualifications
    `--detail` explains, then per parent of native children a `children`
    line naming its bound rows, the children bound to unselected work, and
    the unassigned figure outside the total,
    and a `family` line with the reconciliation status and each residual
    counter that does not reconcile. An amount not established is shown as
    its known subtotal, as `least–most` for a list price in doubt, or as `≥`
    the least an overlapping figure is known to be, with its status
    beside it. `--detail` prints the per-category report instead. `--by
    agent|role|model|harness|change|session`, repeatable or comma-separated,
    groups the counted rows with one subtotal per group; a subtotal never
    adds incompatible accounting domains and shows their partitions as the
    total does. `change` gives each selected change its subtotal: a divided
    session joins each by its share of it, never by its membership, and a
    session several selected changes hold undivided forms one group naming
    them. A model groups under the id its recording gives, namespace and
    case kept (`z-ai/glm-5.3-flash`). `--json` carries the same rows, total, allocated total,
    unattributed figure, qualification count, groups, families and price
    table under `table`, each session's segments, shares, run figures and unattributed
    parts under `sessions[].split`, each item's allocated figures under
    `work[].allocated`, the price table under `prices`, and a footprint under
    `footprint`.
