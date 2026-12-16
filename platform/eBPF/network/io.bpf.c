// SPDX-License-Identifier: BSD-2-Clause
#include "../scope.h"
#include <bpf/bpf_tracing.h>
#include <linux/in.h>

enum { MSG_PEEK = 0x2, MSG_ERRQUEUE = 0x2000 };

struct sock {
    __u16 sk_protocol;
} __attribute__((preserve_access_index));

struct socket {
    struct sock *sk;
} __attribute__((preserve_access_index));

struct msghdr;

struct totals {
    __u64 bytes;
    __u64 successful_calls;
    __u64 failed_calls;
};

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(max_entries, 1);
    __type(key, __u32);
    __type(value, struct scope);
} SETTINGS SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_PERCPU_ARRAY);
    __uint(max_entries, 8);
    __type(key, __u32);
    __type(value, struct totals);
} TOTALS SEC(".maps");

static __always_inline int account(struct socket *socket, __u32 index, __u64 size, int ret)
{
    __u32 zero = 0;
    struct scope *config = bpf_map_lookup_elem(&SETTINGS, &zero);
    if (!config || !config->namespace_tgid)
        return 0;
    struct bpf_pidns_info identity = {};
    if (in_scope(config, bpf_get_current_cgroup_id(), &identity) != IN_SCOPE)
        return 0;
    __u16 protocol = BPF_CORE_READ(socket, sk, sk_protocol);
    if (protocol == IPPROTO_UDP)
        index += 2;
    else if (protocol != IPPROTO_TCP)
        return 0;
    struct totals *totals = bpf_map_lookup_elem(&TOTALS, &index);
    if (!totals)
        return 0;
    if (ret < 0) {
        __sync_fetch_and_add(&totals->failed_calls, 1);
    } else {
        __u64 bytes = ret;
        if (bytes > size)
            bytes = size;
        __sync_fetch_and_add(&totals->bytes, bytes);
        __sync_fetch_and_add(&totals->successful_calls, 1);
    }
    return 0;
}

SEC("fexit/inet_sendmsg")
int BPF_PROG(io_ipv4_send, struct socket *socket, struct msghdr *msg, __u64 size, int ret)
{
    return account(socket, 0, size, ret);
}

SEC("fexit/inet_recvmsg")
int BPF_PROG(io_ipv4_receive, struct socket *socket, struct msghdr *msg, __u64 size, int flags, int ret)
{
    if (flags & (MSG_PEEK | MSG_ERRQUEUE))
        return 0;
    return account(socket, 1, size, ret);
}

SEC("fexit/inet6_sendmsg")
int BPF_PROG(io_ipv6_send, struct socket *socket, struct msghdr *msg, __u64 size, int ret)
{
    return account(socket, 4, size, ret);
}

SEC("fexit/inet6_recvmsg")
int BPF_PROG(io_ipv6_receive, struct socket *socket, struct msghdr *msg, __u64 size, int flags, int ret)
{
    if (flags & (MSG_PEEK | MSG_ERRQUEUE))
        return 0;
    return account(socket, 5, size, ret);
}

char LICENSE[] SEC("license") = "Dual BSD/GPL";
