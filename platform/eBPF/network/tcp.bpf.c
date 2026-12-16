// SPDX-License-Identifier: BSD-2-Clause
#include "../scope.h"
#include <bpf/bpf_endian.h>
#include <bpf/bpf_tracing.h>
#include <linux/in.h>
#include <linux/in6.h>

enum { IPV4 = 2, IPV6 = 10 };
enum { TCP_ESTABLISHED = 1, TCP_SYN_SENT = 2, TCP_SYN_RECV = 3, TCP_CLOSE = 7 };

struct sock_common {
    __be32 skc_daddr;
    __be16 skc_dport;
    __u16 skc_family;
    struct in6_addr skc_v6_daddr;
} __attribute__((preserve_access_index));

struct sock {
    struct sock_common __sk_common;
    __u16 sk_protocol;
} __attribute__((preserve_access_index));

struct settings {
    struct scope scope;
    __u64 sample_ppm;
};

enum stat {
    STARTS,
    SAMPLED_OUT,
    READ_FAILURES,
    PENDING_DROPS,
    ESTABLISHED,
    CLOSED,
    EMITTED,
    RING_DROPS,
    NAMESPACE_MISSES,
    COUNTER_COUNT,
};

struct connection {
    __u64 started_ns;
    __u64 duration_ns;
    __u64 cgroup_id;
    __u32 host_tgid;
    __u32 host_tid;
    __u32 namespace_tgid;
    __u32 namespace_tid;
    __u8 address[16];
    __u16 port;
    __u16 family;
    __u32 outcome;
};

_Static_assert(sizeof(struct connection) == 64, "TCP connection event ABI");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(max_entries, 1);
    __type(key, __u32);
    __type(value, struct settings);
} SETTINGS SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_HASH);
    __uint(max_entries, 4096);
    __type(key, __u64);
    __type(value, struct connection);
} PENDING SEC(".maps");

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

static __always_inline int start(const struct sock *sk)
{
    __u32 zero = 0;
    struct settings *config = bpf_map_lookup_elem(&SETTINGS, &zero);
    if (!config || !config->scope.namespace_tgid)
        return 0;
    if (BPF_CORE_READ(sk, sk_protocol) != IPPROTO_TCP)
        return 0;
    __u64 cgroup = bpf_get_current_cgroup_id();
    struct bpf_pidns_info identity = {};
    enum scope_match scope = in_scope(&config->scope, cgroup, &identity);
    if (scope == NAMESPACE_MISS)
        increment(NAMESPACE_MISSES);
    if (scope != IN_SCOPE)
        return 0;

    increment(STARTS);
    if (config->sample_ppm < 1000000 &&
        ((__u64)bpf_get_prandom_u32() * 1000000 >> 32) >= config->sample_ppm) {
        increment(SAMPLED_OUT);
        return 0;
    }
    __u64 cookie = bpf_get_socket_cookie((void *)sk);
    __u64 host = bpf_get_current_pid_tgid();
    struct connection pending = {
        .started_ns = bpf_ktime_get_ns(),
        .cgroup_id = cgroup,
        .host_tgid = host >> 32,
        .host_tid = (__u32)host,
        .namespace_tgid = identity.tgid,
        .namespace_tid = identity.pid,
    };
    __be16 port = 0;
    if (!cookie ||
        BPF_CORE_READ_INTO(&pending.family, sk, __sk_common.skc_family) ||
        BPF_CORE_READ_INTO(&port, sk, __sk_common.skc_dport))
        goto read_failed;
    pending.port = bpf_ntohs(port);
    if (pending.family == IPV4) {
        if (bpf_core_read(pending.address, 4, &sk->__sk_common.skc_daddr))
            goto read_failed;
    } else if (pending.family == IPV6 && bpf_core_field_exists(sk->__sk_common.skc_v6_daddr)) {
        if (bpf_core_read(pending.address, sizeof(pending.address), &sk->__sk_common.skc_v6_daddr))
            goto read_failed;
    } else {
        goto read_failed;
    }
    if (bpf_map_update_elem(&PENDING, &cookie, &pending, BPF_NOEXIST))
        increment(PENDING_DROPS);
    return 0;

read_failed:
    increment(READ_FAILURES);
    return 0;
}

SEC("tp_btf/inet_sock_set_state")
int BPF_PROG(tcp_state, const struct sock *sk, int old_state, int new_state)
{
    if (new_state == TCP_SYN_SENT && old_state != TCP_SYN_SENT)
        return start(sk);
    if ((old_state != TCP_SYN_SENT && old_state != TCP_SYN_RECV) ||
        (new_state != TCP_ESTABLISHED && new_state != TCP_CLOSE))
        return 0;
    __u64 cookie = bpf_get_socket_cookie((void *)sk);
    struct connection *pending = bpf_map_lookup_elem(&PENDING, &cookie);
    if (!pending)
        return 0;
    struct connection event = *pending;
    if (bpf_map_delete_elem(&PENDING, &cookie))
        return 0;
    increment(new_state == TCP_ESTABLISHED ? ESTABLISHED : CLOSED);
    event.duration_ns = bpf_ktime_get_ns() - event.started_ns;
    event.outcome = new_state;
    if (bpf_ringbuf_output(&EVENTS, &event, sizeof(event), 0))
        increment(RING_DROPS);
    else
        increment(EMITTED);
    return 0;
}

char LICENSE[] SEC("license") = "Dual BSD/GPL";
