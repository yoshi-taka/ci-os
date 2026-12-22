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
	n = split("tmpdskfs_lookup tmpdskfs_create tmpdskfs_atomic_open tmpdskfs_read_iter tmpdskfs_write_iter tmpdskfs_rename tmpdskfs_unlink tmpdskfs_link tmpdskfs_fsync tmpdskfs_statfs tmpdskfs_mmap tmpdskfs_direct_fault tmpdskfs_direct_fault_around tmpdskfs_read_folio tmpdskfs_writepages tmpdskfs_ns_lookup tmpdskfs_ns_lookup_iget tmpdskfs_ns_lookup_or_create_file tmpdskfs_ns_iget tmpdskfs_ns_create tmpdskfs_ns_create_file tmpdskfs_ns_unlink tmpdskfs_ns_link tmpdskfs_ns_rename tmpdskfs_ns_readdir tmpdskfs_read_segments tmpdskfs_write_prepare tmpdskfs_write_commit tmpdskfs_extent_run tmpdskfs_release_inode", want, " ")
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
