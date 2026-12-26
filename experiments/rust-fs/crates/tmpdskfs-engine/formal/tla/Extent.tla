------------------------- MODULE Extent -------------------------
\* State-machine model of ExtentMap::insert / truncate / punch with a
\* byte-level abstraction, small domains and exhaustive TLC exploration.
\*
\* FailMode = "old": allocation failure during insert still mutates the
\*   extent list (the C bug fixed in 1a22840).
\* FailMode = "new": allocation is reserved first; on failure nothing changes.
\*
\* The merge optimisation is omitted because it does not change the mapping.

EXTENDS Naturals, Sequences, TLC

CONSTANTS MaxOff, MaxData, MaxLen, FailMode

ASSUME MaxOff \in Nat /\ MaxOff > 0
ASSUME MaxData \in Nat /\ MaxData > 0
ASSUME MaxLen \in Nat /\ MaxLen > 0
ASSUME FailMode \in {"old", "new"}

Offsets == 0 .. MaxOff - 1
DataOffsets == 0 .. MaxData - 1
NONE == MaxData

VARIABLES extents, model, failNext

vars == <<extents, model, failNext>>

ElemEnd(e) == e.foff + e.len

---------------------------------------------------------------------
\* Byte-level abstraction of an extent sequence.

Decode(s) ==
  [o \in Offsets |->
     LET hits == {i \in 1 .. Len(s) : s[i].foff <= o /\ o < ElemEnd(s[i])}
     IN IF hits = {}
        THEN NONE
        ELSE LET i == CHOOSE j \in hits : TRUE
             IN s[i].doff + (o - s[i].foff)]

---------------------------------------------------------------------
\* Pieces contributed by one old extent when [foff, end) is replaced.
\* With fail, the split's right half is dropped: the old code trimmed the
\* left part before knowing whether the right allocation succeeded.

Pieces(e, foff, end, fail) ==
  IF ElemEnd(e) <= foff \/ e.foff >= end
  THEN <<e>>
  ELSE IF e.foff < foff /\ end < ElemEnd(e)
       THEN IF fail
            THEN <<[foff |-> e.foff, doff |-> e.doff,
                    len |-> foff - e.foff]>>
            ELSE <<[foff |-> e.foff, doff |-> e.doff,
                    len |-> foff - e.foff],
                   [foff |-> end, doff |-> e.doff + (end - e.foff),
                    len |-> ElemEnd(e) - end]>>
  ELSE IF e.foff < foff
       THEN <<[foff |-> e.foff, doff |-> e.doff, len |-> foff - e.foff]>>
  ELSE IF end < ElemEnd(e)
       THEN <<[foff |-> end, doff |-> e.doff + (end - e.foff),
               len |-> ElemEnd(e) - end]>>
  ELSE <<>>

RECURSIVE Flatten(_)
Flatten(ss) == IF Len(ss) = 0 THEN <<>> ELSE ss[1] \o Flatten(Tail(ss))

RECURSIVE InsertSorted(_, _)
InsertSorted(s, e) ==
  IF Len(s) = 0
  THEN <<e>>
  ELSE IF e.foff < s[1].foff
       THEN <<e>> \o s
       ELSE <<s[1]>> \o InsertSorted(Tail(s), e)

---------------------------------------------------------------------
\* Truncation.

TruncExt(e, size) ==
  IF e.foff >= size
  THEN <<>>
  ELSE IF ElemEnd(e) > size
       THEN <<[foff |-> e.foff, doff |-> e.doff, len |-> size - e.foff]>>
       ELSE <<e>>

Truncated(s, size) ==
  Flatten([i \in 1 .. Len(s) |-> TruncExt(s[i], size)])

---------------------------------------------------------------------
\* Punching [start, end): the same split/trim/remove rules as insert's
\* replacement without inserting a new mapping. `Pieces(..., FALSE)` keeps
\* both sides of a straddling extent and preserves their doff values.

Punched(s, start, end) ==
  Flatten([i \in 1 .. Len(s) |-> Pieces(s[i], start, end, FALSE)])

---------------------------------------------------------------------
\* Actions.

Insert(foff, doff, len) ==
  LET end == foff + len
      e == [foff |-> foff, doff |-> doff, len |-> len]
      fail == failNext
      flat == Flatten([i \in 1 .. Len(extents) |->
                         Pieces(extents[i], foff, end, fail)])
      next == IF FailMode = "new" /\ fail
              THEN extents
              ELSE IF fail
                   THEN flat
                   ELSE InsertSorted(flat, e)
  IN /\ extents' = next
     /\ model' = IF FailMode = "new" /\ fail
                 THEN model
                 ELSE [o \in Offsets |->
                         IF foff <= o /\ o < end
                         THEN doff + (o - foff)
                         ELSE model[o]]
     /\ failNext' \in BOOLEAN

Truncate(size) ==
  /\ extents' = Truncated(extents, size)
  /\ model' = [o \in Offsets |-> IF o < size THEN model[o] ELSE NONE]
  /\ UNCHANGED failNext

Punch(start, end) ==
  /\ extents' = Punched(extents, start, end)
  /\ model' = [o \in Offsets |->
                  IF start <= o /\ o < end THEN NONE ELSE model[o]]
  /\ UNCHANGED failNext

Next ==
  \/ \E foff \in Offsets, doff \in DataOffsets, len \in 1 .. MaxLen :
       foff + len <= MaxOff /\ Insert(foff, doff, len)
  \/ \E size \in 0 .. MaxOff : Truncate(size)
  \/ \E start, end \in 0 .. MaxOff :
       start <= end /\ Punch(start, end)

Init ==
  /\ extents = <<>>
  /\ model = [o \in Offsets |-> NONE]
  /\ failNext \in BOOLEAN

Spec == Init /\ [][Next]_vars

---------------------------------------------------------------------
\* Invariants.

SortedNonOverlap ==
  \A i, j \in 1 .. Len(extents) : i < j => ElemEnd(extents[i]) <= extents[j].foff

PositiveLen == \A i \in 1 .. Len(extents) : extents[i].len > 0

WithinBounds == \A i \in 1 .. Len(extents) : ElemEnd(extents[i]) <= MaxOff

ModelOK == Decode(extents) = model

Inv == SortedNonOverlap /\ PositiveLen /\ WithinBounds /\ ModelOK
=================================================================
