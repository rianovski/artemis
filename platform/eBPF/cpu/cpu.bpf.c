// SPDX-License-Identifier: BSD-2-Clause
#include <linux/bpf.h>
#include <bpf/bpf_helpers.h>

struct settings {
    __u64 namespace_tgid;
    __u64 namespace_dev;
    __u64 namespace_ino;
    __u64 kernel_stacks;
};

struct sample_key {
    __u32 host_tgid;
    __u32 host_tid;
    __u32 namespace_tgid;
    __u32 namespace_tid;
    __s32 user_stack;
    __s32 kernel_stack;
    char comm[16];
};
_Static_assert(sizeof(struct sample_key) == 40, "sample key ABI");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(max_entries, 1);
    __type(key, __u32);
    __type(value, struct settings);
} SETTINGS SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_HASH);
    __uint(max_entries, 4096);
    __type(key, struct sample_key);
    __type(value, __u64);
} COUNTS SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_STACK_TRACE);
    __uint(max_entries, 8192);
    __type(key, __u32);
    __type(value, __u64[127]);
} STACKS SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(max_entries, 7);
    __type(key, __u32);
    __type(value, __u64);
} STATS SEC(".maps");

static __always_inline void increment(__u32 index)
{
    __u64 *value = bpf_map_lookup_elem(&STATS, &index);
    if (value)
        __sync_fetch_and_add(value, 1);
}

SEC("perf_event")
int sample_cpu(void *ctx)
{
    __u32 zero = 0;
    struct settings *config = bpf_map_lookup_elem(&SETTINGS, &zero);
    if (!config || !config->namespace_tgid)
        return 0;
    increment(0);
    struct bpf_pidns_info identity = {};
    if (bpf_get_ns_current_pid_tgid(config->namespace_dev, config->namespace_ino,
                                   &identity, sizeof(identity))) {
        increment(6);
        return 0;
    }
    if (identity.tgid != config->namespace_tgid)
        return 0;
    increment(1);

    struct sample_key key = {};
    __u64 host = bpf_get_current_pid_tgid();
    key.host_tgid = host >> 32;
    key.host_tid = (__u32)host;
    key.namespace_tgid = identity.tgid;
    key.namespace_tid = identity.pid;
    bpf_get_current_comm(key.comm, sizeof(key.comm));
    key.user_stack = bpf_get_stackid(ctx, &STACKS, BPF_F_USER_STACK);
    key.kernel_stack = -1;
    if (key.user_stack < 0)
        increment(3);
    if (config->kernel_stacks) {
        key.kernel_stack = bpf_get_stackid(ctx, &STACKS, 0);
        if (key.kernel_stack < 0)
            increment(4);
    }

    __u64 *value = bpf_map_lookup_elem(&COUNTS, &key);
    if (value) {
        __sync_fetch_and_add(value, 1);
    } else {
        __u64 one = 1;
        if (bpf_map_update_elem(&COUNTS, &key, &one, BPF_NOEXIST)) {
            value = bpf_map_lookup_elem(&COUNTS, &key);
            if (value)
                __sync_fetch_and_add(value, 1);
            else
                increment(5);
        }
    }
    return 0;
}

char LICENSE[] SEC("license") = "Dual BSD/GPL";
