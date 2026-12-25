THE HISTORY MODEL
  Git is the accepted history and the object store; arc records what the
  work behind that history knew, tried, and was accepted on. Five things
  carry it, each defined as much by what it is not.

  A registration is content with a contract: a tree, the brief version it
  answers, its producers, and the registrations it continues or adopts. It
  opens no change and creates no patchset, and two registrations of one tree
  are two candidates that share storage and nothing else. See CANDIDATES.

  A selection is validation of a named choice, never a choice. The caller
  names the candidate, the destination, the target, and the evaluations it
  relies on; arc checks each ground and records the basis the choice rested
  on, or refuses and records nothing. Permission is not effect: promotion is
  a separate, recoverable transaction whose product is an ordinary patchset,
  reviewed, waived, and integrated as any other. No review belongs to a
  candidate.

  A relation is typed by how it was established. A record is written by a
  tool or by arc as the fact happens: a read, a gate run, a verdict. A claim
  is somebody's declaration, attributed and unchecked beyond the citations it
  names; a declaration is never a read. An inference is what arc derives
  from other records, labelled with the rule and source it came from. `arc
  explain` gives every row one standing: `recorded`, `declared`,
  `inferred`, `absent` (nothing records it), or `unavailable` (its source
  cannot be read now): and nothing reads stronger than its source: a
  declaration never renders as recorded, an inference never as declared, and
  an absence is shown, never omitted. See CONTEXT.

  A retention root is a selection or a promotion. It reaches its candidate
  and what that candidate's parents and adoptions carry. arc never collects
  on its own: `arc candidate retire` deletes a pin only when no root reaches
  it, on the operator's command, and retirement deletes a pin, never an
  event. Reusing an evaluation supplies no pin root for its registration or
  ancestry. An otherwise-unrooted supplier may retire; its registration,
  evaluation and the basis's original references remain evidence, and the
  chosen registration pins the evaluated tree.

  A debt is a record of review that did not happen, carried with the
  coverage the work did have, its coordinates, and who produced it. A later
  independent read of the shipped revision that approves it or requests
  changes discharges it; a
  discharge never rewrites the basis the integration was accepted on. See REVIEW COVERAGE AND DEBT.

  `arc explain <change>` reads a change's history through these, `arc
  candidate` and `arc context` write them, and `arc stats --provenance`
  counts how often each provenance record was written where it could have
  been.
