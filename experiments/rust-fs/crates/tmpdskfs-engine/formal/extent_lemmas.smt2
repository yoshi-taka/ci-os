; Formal lemmas for the extent map arithmetic (tmpdskfs-engine/src/extent.rs).
;
; Values are modeled as mathematical integers with explicit u64 bounds
; (M64 = 2^64 - 1). Each lemma asserts the negation of the property; an
; `unsat` answer proves it for all values in the stated domain. This verifies
; the arithmetic of the algorithm, not the Rust code itself: the differential
; tests connect the two (see AGENTS.md's verification rules).

(set-logic QF_LIA)

(define-fun M64 () Int 18446744073709551615)

; L1: splitting a strictly containing extent preserves its total length.
;     (foff - e.foff) + (end - foff) + (e.end - end) = e.len
(push)
(declare-const e_foff Int)
(declare-const e_end Int)
(declare-const foff Int)
(declare-const end Int)
(assert (<= 0 e_foff))
(assert (< e_foff foff))
(assert (< end e_end))
(assert (<= e_end M64))
(assert (not (= (+ (- foff e_foff) (- end foff) (- e_end end))
                (- e_end e_foff))))
(check-sat)
(pop)

; L2: the right half of a split keeps data-offset continuity:
;     right.doff + right.len = old.doff + old.len
(push)
(declare-const e_foff Int)
(declare-const e_end Int)
(declare-const e_doff Int)
(declare-const end Int)
(assert (<= 0 e_foff))
(assert (< e_foff end))
(assert (< end e_end))
(assert (<= 0 e_doff))
(assert (<= (+ e_doff (- e_end e_foff)) M64))
(assert (not (= (+ e_doff (- end e_foff) (- e_end end))
                (+ e_doff (- e_end e_foff)))))
(check-sat)
(pop)

; L3: no overflow when computing the right half's data offset and length.
(push)
(declare-const e_foff Int)
(declare-const e_end Int)
(declare-const e_doff Int)
(declare-const end Int)
(assert (<= 0 e_foff))
(assert (<= e_foff end))
(assert (<= end e_end))
(assert (<= e_end M64))
(assert (<= 0 e_doff))
(assert (<= (+ e_doff (- e_end e_foff)) M64))
(assert (not (and (<= (+ e_doff (- end e_foff)) M64)
                  (<= (- e_end end) M64))))
(check-sat)
(pop)

; L4: truncation inside an extent keeps a positive length and the new end.
(push)
(declare-const e_foff Int)
(declare-const e_end Int)
(declare-const size Int)
(assert (<= 0 e_foff))
(assert (< e_foff size))
(assert (<= size e_end))
(assert (<= e_end M64))
(assert (not (and (<= 1 (- size e_foff))
                  (= (+ e_foff (- size e_foff)) size))))
(check-sat)
(pop)

; L5: merging contiguous neighbours preserves the byte mapping.
(push)
(declare-const a_foff Int)
(declare-const a_len Int)
(declare-const a_doff Int)
(declare-const b_foff Int)
(declare-const b_len Int)
(declare-const b_doff Int)
(declare-const x Int)
(assert (<= 0 a_len))
(assert (<= 0 b_len))
(assert (= b_foff (+ a_foff a_len)))
(assert (= b_doff (+ a_doff a_len)))
(assert (<= 0 x))
(assert (< x (+ a_len b_len)))
(assert (not (= (+ a_doff x)
                (ite (< x a_len)
                     (+ a_doff x)
                     (+ b_doff (- x a_len))))))
(check-sat)
(pop)

; L6: a mapped segment never crosses the end of its request range.
(push)
(declare-const pos Int)
(declare-const e_end Int)
(declare-const end Int)
(assert (< pos e_end))
(assert (< pos end))
(assert (not (and (<= 1 (ite (< (- e_end pos) (- end pos))
                            (- e_end pos)
                            (- end pos)))
                  (<= (+ pos (ite (< (- e_end pos) (- end pos))
                                  (- e_end pos)
                                  (- end pos)))
                      end))))
(check-sat)
(pop)
