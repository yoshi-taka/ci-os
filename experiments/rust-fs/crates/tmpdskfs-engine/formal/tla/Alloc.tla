------------------------- MODULE Alloc -------------------------
\* State-machine model of SharedExtents order-class free-list allocator
\* (vfs_probe_rust.rs): exact-size power-of-two blocks, stack free list per
\* order, bump pointer only when a class is empty.
\*
\* Mode = "new": the implemented pop/push algorithm.
\* Mode = "dup": allocation forgets to advance the free-list head, so the
\*   same block is handed out twice. NoDouble must catch it, otherwise the
\*   model is not checking the property it claims to.

EXTENDS Naturals, Sequences, FiniteSets, TLC

CONSTANTS MaxOrder, MaxSlots, Mode

ASSUME MaxOrder \in 0 .. 2
ASSUME MaxSlots \in 1 .. 8
ASSUME Mode \in {"new", "dup"}

Orders == 0 .. MaxOrder
Slots == 0 .. MaxSlots - 1
Descriptors == Orders \X Slots

Size(o) == 2^o

VARIABLES head, link, bump, live, allocs, freeSet

vars == <<head, link, bump, live, allocs, freeSet>>

Init ==
  /\ head = [o \in Orders |-> 0]
  /\ link = [s \in Slots |-> 0]
  /\ bump = 0
  /\ live = 0
  /\ allocs = [d \in Descriptors |-> 0]
  /\ freeSet = {}

---------------------------------------------------------------------
\* Exact allocation: pop the first free block of this order or bump.
\* The returned descriptor is recorded whether or not it overlaps.

Alloc(o) ==
  LET h == head[o]
      off == IF h = 0 THEN bump ELSE h - 1
      canPop == h /= 0
      canBump == h = 0 /\ bump + Size(o) <= MaxSlots
      nextHead ==
        IF h = 0 THEN 0
        ELSE IF Mode = "dup" THEN h ELSE link[h - 1]
  IN /\ (canPop \/ canBump)
     /\ head' = [head EXCEPT ![o] = nextHead]
     /\ bump' = IF h = 0 THEN bump + Size(o) ELSE bump
     /\ live' = live + Size(o)
     /\ allocs' = [allocs EXCEPT ![<<o, off>>] = @ + 1]
     /\ freeSet' =
          IF h = 0 THEN freeSet ELSE freeSet \ {<<o, off>>}
     /\ link' = link

Free(o, off) ==
  LET d == <<o, off>> IN
  /\ allocs[d] > 0
  /\ live >= Size(o)
  /\ head' = [head EXCEPT ![o] = off + 1]
  /\ link' = [link EXCEPT ![off] = head[o]]
  /\ bump' = bump
  /\ live' = live - Size(o)
  /\ allocs' = [allocs EXCEPT ![d] = @ - 1]
  /\ freeSet' = freeSet \cup {d}

Next ==
  \/ \E o \in Orders : Alloc(o)
  \/ \E o \in Orders, off \in Slots : Free(o, off)

Spec == Init /\ [][Next]_vars

---------------------------------------------------------------------
\* Invariants.

BlockSlots(o, off) == off .. off + Size(o) - 1

RECURSIVE SlotCountOff(_, _, _)
SlotCountOff(s, o, off) ==
  IF off < 0 THEN 0
  ELSE
    (IF off <= s /\ s < off + Size(o)
     THEN allocs[<<o, off>>] ELSE 0)
    + SlotCountOff(s, o, off - 1)

RECURSIVE SlotCountAt(_, _)
SlotCountAt(s, o) ==
  IF o > MaxOrder THEN 0
  ELSE SlotCountOff(s, o, MaxSlots - 1) + SlotCountAt(s, o + 1)

SlotCount(s) == SlotCountAt(s, 0)

\* A slot covered by two live allocations means double allocation.
NoDouble == \A s \in Slots : SlotCount(s) <= 1

RECURSIVE SumOrder(_, _)
SumOrder(o, off) ==
  IF off < 0 THEN 0
  ELSE
    Size(o) * allocs[<<o, off>>] + SumOrder(o, off - 1)

RECURSIVE SumOrders(_)
SumOrders(o) ==
  IF o > MaxOrder THEN 0
  ELSE SumOrder(o, MaxSlots - 1) + SumOrders(o + 1)

LiveCount == live = SumOrders(0)

InBounds ==
  /\ \A o \in Orders, off \in Slots :
       allocs[<<o, off>>] > 0 => off + Size(o) <= bump
  /\ \A <<o, off>> \in freeSet : off + Size(o) <= bump

\* A free-list chain must be a duplicate-free, in-range list matching the
\* ghost free set for its order. The bound also turns a cycle into a mismatch.
RECURSIVE Chain(_, _)
Chain(h, n) ==
  IF h = 0 \/ n = 0 THEN <<>>
  ELSE IF h - 1 >= MaxSlots THEN <<h - 1>>
  ELSE <<h - 1>> \o Chain(link[h - 1], n - 1)

ChainOK ==
  \A o \in Orders :
    LET ch == Chain(head[o], MaxSlots + 1)
        elems == {ch[i] : i \in 1 .. Len(ch)}
        expected == {p[2] : p \in {q \in freeSet : q[1] = o}}
    IN /\ Len(ch) = Cardinality(elems)
       /\ \A x \in elems : x \in Slots
       /\ elems = expected

FreeNoOverlap ==
  /\ \A p \in freeSet, q \in freeSet :
       p /= q =>
         \A s \in BlockSlots(p[1], p[2]) : s \notin BlockSlots(q[1], q[2])
  /\ \A p \in freeSet :
       \A s \in BlockSlots(p[1], p[2]) : SlotCount(s) = 0

Inv == NoDouble /\ LiveCount /\ InBounds /\ ChainOK /\ FreeNoOverlap
=================================================================
