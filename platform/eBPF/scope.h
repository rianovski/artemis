// SPDX-License-Identifier: BSD-2-Clause
#ifndef ARTEMIS_SCOPE_H
#define ARTEMIS_SCOPE_H

#include <linux/bpf.h>
#include <bpf/bpf_core_read.h>
#include <bpf/bpf_helpers.h>

struct task_struct {
    int pid;
    int exit_code;
    struct task_struct *group_leader;
    __u64 start_boottime;
} __attribute__((preserve_access_index));

struct scope {
    __u64 namespace_tgid;
    __u64 namespace_dev;
    __u64 namespace_ino;
    __u64 scope_cgroup;
    __u64 start_ticks;
    __u64 nanos_per_tick;
};

enum scope_match { OUTSIDE_SCOPE, NAMESPACE_MISS, IN_SCOPE };

static __always_inline enum scope_match in_scope(
    const struct scope *scope, __u64 cgroup, struct bpf_pidns_info *identity)
{
    if (!scope->namespace_tgid || (scope->scope_cgroup && cgroup != scope->scope_cgroup))
        return OUTSIDE_SCOPE;
    if (bpf_get_ns_current_pid_tgid(scope->namespace_dev, scope->namespace_ino,
                                   identity, sizeof(*identity)))
        return NAMESPACE_MISS;
    if (!scope->scope_cgroup) {
        if (identity->tgid != scope->namespace_tgid || !scope->nanos_per_tick)
            return OUTSIDE_SCOPE;
        struct task_struct *current = (void *)bpf_get_current_task_btf();
        __u64 start = BPF_CORE_READ(current, group_leader, start_boottime);
        if (start / scope->nanos_per_tick != scope->start_ticks)
            return OUTSIDE_SCOPE;
    }
    return IN_SCOPE;
}

#endif
