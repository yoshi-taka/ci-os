; Non-vacuity check for backing_contract.smt2: using selector 0 on a raw
; block device reaches a mapping with no aops, the counterexample behind the
; 2026-12-26 mmap Oops. This query must be sat.

(set-logic QF_LIA)

(declare-const kind Int)
(declare-const selector Int)
(assert (= kind 1))       ; raw block device
(assert (= selector 0))   ; file_inode(f)->i_mapping (device node inode)

(define-fun has_read_folio ((s Int)) Bool
  (or (= kind 0) (= s 1)))
(define-fun active ((s Int)) Bool
  (or (= kind 0) (= s 1)))

(assert (not (has_read_folio selector)))
(assert (not (active selector)))
(check-sat)
