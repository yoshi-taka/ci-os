#!/usr/bin/env bash
# Static instruction / memory-operand counts for hot-path symbols.
# This complements the dynamic path counters (locks, allocations, copies,
# backing calls) with code-size and memory-access instruction counts.
set -euo pipefail
KO=${1:?usage: insn_audit.sh <module.ko>}
OBJDUMP=${OBJDUMP:-objdump}
"$OBJDUMP" -d --no-show-raw-insn "$KO" | awk '
BEGIN {
	FS = "\t"
	n = split("rustfs_lookup rustfs_create rustfs_atomic_open rustfs_read_iter rustfs_write_iter rustfs_rename rustfs_unlink rustfs_fsync rustfs_mmap rustfs_direct_fault rustfs_direct_fault_around rustfs_read_folio rustfs_writepages rustfs_ns_lookup rustfs_ns_lookup_iget rustfs_ns_lookup_or_create_file rustfs_ns_iget rustfs_ns_create rustfs_ns_create_file rustfs_ns_unlink rustfs_ns_rename rustfs_ns_readdir rustfs_read_segments rustfs_write_prepare rustfs_write_commit rustfs_extent_run rustfs_release_inode", want, " ")
	for (i = 1; i <= n; i++) wanted[want[i]] = 1
	print "symbol,instructions,mem_ops,stack_ops"
}
/^[0-9a-f]+ <.*>:$/ {
	sym = $0
	sub(/^[0-9a-f]+ </, "", sym)
	sub(/>:$/, "", sym)
	cur = (sym in wanted) ? sym : ""
	if (cur != "") {
		insn[cur] = 0; mem[cur] = 0; stk[cur] = 0; seen[cur] = 1
	}
	next
}
cur != "" && /^[[:space:]]+[0-9a-f]+:/ {
	insn[cur]++
	line = $0
	sub(/^[[:space:]]+[0-9a-f]+:[[:space:]]+/, "", line)
	op = line
	sub(/[[:space:]].*$/, "", op)
	if (op ~ /^(lea|nop|endbr64|data16|cs)$/)
		next
	if (line ~ /\(%/) {
		mem[cur]++
		if (line ~ /\(%rsp\)/ || line ~ /\(%rbp\)/ || line ~ /%fs:/)
			stk[cur]++
	}
}
END {
	for (i = 1; i <= n; i++) {
		sym = want[i]
		if (sym in seen)
			printf "%s,%d,%d,%d\n", sym, insn[sym], mem[sym], stk[sym]
	}
}'
