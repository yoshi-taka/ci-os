; Backing page-cache mapping contract (vfs_probe_main.c).
;
; A backing handle is either a regular file (kind 0) or a raw block device
; (kind 1). Page-cache access has two possible mapping selectors:
;   selector 0: file_inode(f)->i_mapping
;   selector 1: f->f_mapping
; For a regular file both are the same active mapping with aops. For a block
; device, selector 0 is the /dev node inode's empty mapping (no read_folio),
; while selector 1 is the block device bd_inode mapping installed by
; blkdev_open(). Every backing access must use selector 1.

(set-logic QF_LIA)

(declare-const kind Int)
(declare-const selector Int)
(assert (or (= kind 0) (= kind 1)))
(assert (or (= selector 0) (= selector 1)))

; Linux contract facts, stated without assuming which selector the caller uses.
(define-fun active ((s Int)) Bool
  (or (= kind 0) (= s 1)))
(define-fun has_read_folio ((s Int)) Bool
  (or (= kind 0) (= s 1)))
(define-fun has_writepages ((s Int)) Bool
  (or (= kind 0) (= s 1)))
(define-fun has_dirty_folio ((s Int)) Bool
  (or (= kind 0) (= s 1)))

; B1: read_mapping_page on f->f_mapping always has read_folio.
(push)
(assert (= selector 1))
(assert (not (has_read_folio selector)))
(check-sat)
(pop)

; B2: writepages on f->f_mapping always has writepages.
(push)
(assert (= selector 1))
(assert (not (has_writepages selector)))
(check-sat)
(pop)

; B3: dirty_folio on f->f_mapping always has dirty_folio.
(push)
(assert (= selector 1))
(assert (not (has_dirty_folio selector)))
(check-sat)
(pop)

; B4: invalidate_mapping_pages on f->f_mapping targets the active cache.
(push)
(assert (= selector 1))
(assert (not (active selector)))
(check-sat)
(pop)
