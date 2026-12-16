// SPDX-License-Identifier: BSD-2-Clause
#include "../scope.h"
#include <bpf/bpf_endian.h>
#include <bpf/bpf_tracing.h>
#include <linux/errno.h>
#include <linux/in.h>
#include <stdbool.h>

struct net;

struct sock {
    __u16 sk_protocol;
} __attribute__((preserve_access_index));

struct sk_buff {
    struct sock *sk;
    __u16 network_header;
    __u16 transport_header;
    __u32 tail;
    __u32 end;
    unsigned char *head;
} __attribute__((preserve_access_index));

struct skb_shared_info {
    __u16 gso_size;
} __attribute__((preserve_access_index));

struct settings {
    struct scope scope;
    __u64 port;
    __u64 max_age_ns;
};

struct transaction {
    __u64 cookie;
    __u8 peer[16];
    __u8 local[16];
    __be16 transaction_id;
    __be16 client_port;
    __be16 resolver_port;
    __u16 ip_version;
};

struct response {
    __u64 start_ns;
    __u64 duration_ns;
    __u64 cgroup_id;
    __u32 host_tgid;
    __u32 host_tid;
    __u32 namespace_tgid;
    __u32 namespace_tid;
    __u8 resolver[16];
    __u16 resolver_port;
    __u8 ip_version;
    __u8 response_flags;
    __u32 state;
};

struct udp_dns_headers {
    __be16 source;
    __be16 destination;
    __be16 length;
    __be16 checksum;
    __be16 transaction_id;
    __be16 flags;
    __be16 question_count;
    __be16 answer_count;
    __be16 authority_count;
    __be16 additional_count;
};

_Static_assert(sizeof(struct transaction) == 48, "DNS transaction key ABI");
_Static_assert(sizeof(struct response) == 64, "DNS response event ABI");
_Static_assert(sizeof(struct udp_dns_headers) == 20, "UDP and DNS header size");

enum counter {
    QUERIES,
    DUPLICATE_QUERIES,
    PENDING_DROPS,
    AMBIGUOUS_RESPONSES,
    LATE_RESPONSES,
    EMITTED,
    RING_DROPS,
    NAMESPACE_MISSES,
    COUNTER_COUNT,
};

enum transaction_state { OPEN, AMBIGUOUS, CLAIMED };

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(max_entries, 1);
    __type(key, __u32);
    __type(value, struct settings);
} SETTINGS SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_HASH);
    __uint(max_entries, 4096);
    __type(key, struct transaction);
    __type(value, struct response);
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

static __always_inline bool dns_packet(const struct sk_buff *skb, __u16 port,
                                       bool reply, struct transaction *key, __u16 *flags)
{
    __u16 network = BPF_CORE_READ(skb, network_header);
    __u16 transport = BPF_CORE_READ(skb, transport_header);
    __u32 tail = BPF_CORE_READ(skb, tail);
    __u32 end = BPF_CORE_READ(skb, end);
    unsigned char *head = BPF_CORE_READ(skb, head);
    if (!head || tail > end || transport <= network ||
        (__u32)transport + sizeof(struct udp_dns_headers) > tail)
        return false;
    struct udp_dns_headers udp;
    if (bpf_probe_read_kernel(&udp, sizeof(udp), head + transport) ||
        bpf_ntohs(udp.length) < sizeof(udp))
        return false;
    __be16 resolver_port = reply ? udp.source : udp.destination;
    if (resolver_port != bpf_htons(port))
        return false;
    *flags = bpf_ntohs(udp.flags);
    if (!!(*flags & 0x8000) != reply || (*flags & 0x7800) ||
        (!reply && !udp.question_count))
        return false;
    struct skb_shared_info *shared = (void *)(head + end);
    __u16 gso_size = 0;
    if (BPF_CORE_READ_INTO(&gso_size, shared, gso_size) || gso_size)
        return false;

    __u8 ip[40];
    __u32 ip_length = transport - network;
    if (ip_length < 20 || bpf_probe_read_kernel(ip, 20, head + network))
        return false;
    key->ip_version = ip[0] >> 4;
    if (key->ip_version == 4) {
        if (ip_length != (__u32)(ip[0] & 15) * 4 || ip[9] != IPPROTO_UDP ||
            (ip[6] & 0x3f) || ip[7])
            return false;
        __builtin_memcpy(key->peer, ip + (reply ? 12 : 16), 4);
        __builtin_memcpy(key->local, ip + (reply ? 16 : 12), 4);
    } else if (key->ip_version == 6) {
        if (ip_length != 40 || ip[6] != IPPROTO_UDP ||
            bpf_probe_read_kernel(ip + 20, 20, head + network + 20))
            return false;
        __builtin_memcpy(key->peer, ip + (reply ? 8 : 24), 16);
        __builtin_memcpy(key->local, ip + (reply ? 24 : 8), 16);
    } else {
        return false;
    }
    key->transaction_id = udp.transaction_id;
    key->client_port = reply ? udp.destination : udp.source;
    key->resolver_port = resolver_port;
    return true;
}

static __always_inline int query(struct sock *sk, const struct sk_buff *skb)
{
    __u32 zero = 0;
    struct settings *config = bpf_map_lookup_elem(&SETTINGS, &zero);
    if (!config || !config->scope.namespace_tgid || !sk ||
        BPF_CORE_READ(sk, sk_protocol) != IPPROTO_UDP)
        return 0;
    __u64 cgroup = bpf_get_current_cgroup_id();
    struct bpf_pidns_info identity = {};
    enum scope_match scope = in_scope(&config->scope, cgroup, &identity);
    if (scope == NAMESPACE_MISS)
        increment(NAMESPACE_MISSES);
    if (scope != IN_SCOPE)
        return 0;

    struct transaction key = {};
    __u16 flags = 0;
    if (!dns_packet(skb, config->port, false, &key, &flags))
        return 0;
    key.cookie = bpf_get_socket_cookie(sk);
    increment(QUERIES);
    if (!key.cookie) {
        increment(PENDING_DROPS);
        return 0;
    }
    __u64 host = bpf_get_current_pid_tgid();
    struct response pending = {
        .start_ns = bpf_ktime_get_ns(),
        .cgroup_id = cgroup,
        .host_tgid = host >> 32,
        .host_tid = (__u32)host,
        .namespace_tgid = identity.tgid,
        .namespace_tid = identity.pid,
        .resolver_port = bpf_ntohs(key.resolver_port),
        .ip_version = key.ip_version,
    };
    __builtin_memcpy(pending.resolver, key.peer, sizeof(key.peer));
    long status = bpf_map_update_elem(&PENDING, &key, &pending, BPF_NOEXIST);
    if (status) {
        struct response *previous = bpf_map_lookup_elem(&PENDING, &key);
        if (previous && __sync_val_compare_and_swap(&previous->state, OPEN, AMBIGUOUS) != CLAIMED) {
            increment(DUPLICATE_QUERIES);
            return 0;
        }
        if (status == -EEXIST)
            status = bpf_map_update_elem(&PENDING, &key, &pending, BPF_NOEXIST);
    }
    if (status)
        increment(PENDING_DROPS);
    return 0;
}

SEC("fentry/ip_send_skb")
int BPF_PROG(dns_ipv4_query, struct net *net, struct sk_buff *skb)
{
    return query(skb->sk, skb);
}

SEC("fentry/ip6_send_skb")
int BPF_PROG(dns_ipv6_query, struct sk_buff *skb)
{
    return query(skb->sk, skb);
}

SEC("fentry/__udp_enqueue_schedule_skb")
int BPF_PROG(dns_reply, struct sock *sk, struct sk_buff *skb)
{
    __u32 zero = 0;
    struct settings *config = bpf_map_lookup_elem(&SETTINGS, &zero);
    if (!config || !config->scope.namespace_tgid)
        return 0;
    struct transaction key = {};
    __u16 flags = 0;
    if (!dns_packet(skb, config->port, true, &key, &flags))
        return 0;
    key.cookie = bpf_get_socket_cookie(sk);
    struct response *pending = bpf_map_lookup_elem(&PENDING, &key);
    if (!pending)
        return 0;
    __u32 state = __sync_lock_test_and_set(&pending->state, CLAIMED);
    if (state == CLAIMED)
        return 0;
    struct response event = *pending;
    if (bpf_map_delete_elem(&PENDING, &key))
        return 0;
    if (state == AMBIGUOUS) {
        increment(AMBIGUOUS_RESPONSES);
        return 0;
    }
    event.duration_ns = bpf_ktime_get_ns() - event.start_ns;
    if (event.duration_ns > config->max_age_ns) {
        increment(LATE_RESPONSES);
        return 0;
    }
    event.response_flags = flags & 0xf;
    if (flags & 0x200)
        event.response_flags |= 0x10;
    if (bpf_ringbuf_output(&EVENTS, &event, sizeof(event), 0))
        increment(RING_DROPS);
    else
        increment(EMITTED);
    return 0;
}

char LICENSE[] SEC("license") = "Dual BSD/GPL";
