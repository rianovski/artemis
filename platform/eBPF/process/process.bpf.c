// SPDX-License-Identifier: BSD-2-Clause
#include "../scope.h"

enum kind {
    FORK,
    EXEC,
    EXIT,
    EMITTED,
    RING_DROPS,
    READ_FAILURES,
    NAMESPACE_MISSES,
    COUNTER_COUNT,
};

struct event {
    __u64 timestamp_ns;
    __u64 cgroup_id;
    __u32 kind;
    __u32 host_tgid;
    __u32 host_tid;
    __u32 namespace_tgid;
    __u32 namespace_tid;
    __u32 related_host_tid;
    __s32 exit_code;
    __u32 cpu;
    char comm[16];
};

_Static_assert(sizeof(struct event) == 64, "process event ABI");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(max_entries, 1);
    __type(key, __u32);
    __type(value, struct scope);
} SETTINGS SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_RINGBUF);
    __uint(max_entries, 262144);
} EVENTS SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_PERCPU_ARRAY);
    __uint(max_entries, COUNTER_COUNT);
    __type(key, __u32);
    __type(value, __u64);
} STATS SEC(".maps");

static __always_inline void increment(__u32 index)
{
    __u64 *value = bpf_map_lookup_elem(&STATS, &index);
    if (value)
        __sync_fetch_and_add(value, 1);
}

static __always_inline int emit(__u32 kind, struct task_struct *task, __u32 old_tid)
{
    __u32 zero = 0;
    struct scope *config = bpf_map_lookup_elem(&SETTINGS, &zero);
    if (!config)
        return 0;
    __u64 cgroup = bpf_get_current_cgroup_id();
    struct bpf_pidns_info identity = {};
    enum scope_match scope = in_scope(config, cgroup, &identity);
    if (scope == NAMESPACE_MISS)
        increment(NAMESPACE_MISSES);
    if (scope != IN_SCOPE)
        return 0;

    increment(kind);
    int detail = 0;
    if ((kind == FORK && bpf_core_read(&detail, sizeof(detail), &task->pid)) ||
        (kind == EXIT && bpf_core_read(&detail, sizeof(detail), &task->exit_code))) {
        increment(READ_FAILURES);
        return 0;
    }
    struct event *event = bpf_ringbuf_reserve(&EVENTS, sizeof(*event), 0);
    if (!event) {
        increment(RING_DROPS);
        return 0;
    }
    __u64 host = bpf_get_current_pid_tgid();
    event->timestamp_ns = bpf_ktime_get_ns();
    event->cgroup_id = cgroup;
    event->kind = kind;
    event->host_tgid = host >> 32;
    event->host_tid = (__u32)host;
    event->namespace_tgid = identity.tgid;
    event->namespace_tid = identity.pid;
    event->related_host_tid = kind == FORK ? (__u32)detail : old_tid;
    event->exit_code = kind == EXIT ? detail : 0;
    event->cpu = bpf_get_smp_processor_id();
    bpf_get_current_comm(event->comm, sizeof(event->comm));
    bpf_ringbuf_submit(event, 0);
    increment(EMITTED);
    return 0;
}

SEC("tp_btf/sched_process_fork")
int process_fork(__u64 *ctx)
{
    return emit(FORK, (void *)ctx[1], 0);
}

SEC("tp_btf/sched_process_exec")
int process_exec(__u64 *ctx)
{
    return emit(EXEC, (void *)ctx[0], (__u32)ctx[1]);
}

SEC("tp_btf/sched_process_exit")
int process_exit(__u64 *ctx)
{
    return emit(EXIT, (void *)ctx[0], 0);
}

char LICENSE[] SEC("license") = "Dual BSD/GPL";
