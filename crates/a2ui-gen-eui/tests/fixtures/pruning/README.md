`seed.a2ui` is a screen written by hand from the catalog; it compiles. `orphan.a2ui` and
`dangling.a2ui` are edits of it that raise the two errors pruning repairs:

- `orphan.a2ui`: `orgCol_children_0_children_1` is dropped from its parent's `children` but keeps
  its statement (`Component 'orgCol_children_0_children_1' is not reachable from 'root' (Orphaned
  component …)`).
- `dangling.a2ui`: `root` names `actionBar`, which no statement defines (`Component 'root'
  references child 'actionBar', which surface 'main' does not hold.`).
