// TCP flows for the Artemis Sensor (phase 3): bytes each way, retransmits and
// open/close per socket, read by the agent every 30 s.
//
// Only hooks that exist unchanged from kernel 4.18 (RHEL 8) to 5.15 are
// used: kprobes on tcp_sendmsg (including its return), tcp_cleanup_rbuf
// and tcp_retransmit_skb,
// and the tracepoint sock:inet_sock_set_state, read at its stable leading
// offsets only. Socket addresses come from struct sock_common
// through CO-RE (the field names below are matched against the kernel's BTF),
// so one object runs on every node.
//
// Build: clang -target bpf -O2 -g -c flows.bpf.c -o flows.bpf.o

typedef unsigned char __u8;
typedef unsigned short __u16;
typedef short __s16;
typedef unsigned int __u32;
typedef unsigned long long __u64;
typedef __u16 __be16;
typedef __u32 __be32;

#define SEC(name) __attribute__((section(name), used))
#define __always_inline inline __attribute__((always_inline))

// Helper IDs from the kernel's uapi (stable).
#ifndef ARTEMIS_BPF_TEST
static void *(*bpf_map_lookup_elem)(void *map, const void *key) = (void *)1;
static long (*bpf_map_update_elem)(void *map, const void *key, const void *value, __u64 flags) = (void *)2;
static long (*bpf_map_delete_elem)(void *map, const void *key) = (void *)3;
static __u64 (*bpf_ktime_get_ns)(void) = (void *)5;
static __u64 (*bpf_get_current_pid_tgid)(void) = (void *)14;
static long (*bpf_probe_read)(void *dst, __u32 size, const void *src) = (void *)4;
static long (*bpf_perf_event_output)(void *ctx, void *map, __u64 flags, void *data, __u64 size) = (void *)25;
#endif

#define BPF_MAP_TYPE_LRU_HASH 9
#define BPF_MAP_TYPE_HASH 1
#define BPF_MAP_TYPE_PERCPU_ARRAY 6
#define BPF_MAP_TYPE_PERF_EVENT_ARRAY 4
#define BPF_ANY 0
#define BPF_NOEXIST 1

struct bpf_map_def {
    unsigned int type;
    unsigned int key_size;
    unsigned int value_size;
    unsigned int max_entries;
    unsigned int map_flags;
};

// Only the fields read; CO-RE relocates them by name.
struct in6_addr {
    __u8 s6_addr[16];
} __attribute__((preserve_access_index));

struct sock_common {
    __be32 skc_daddr;
    __be32 skc_rcv_saddr;
    __be16 skc_dport;
    __u16 skc_num;
    unsigned short skc_family;
    struct in6_addr skc_v6_daddr;
    struct in6_addr skc_v6_rcv_saddr;
} __attribute__((preserve_access_index));

struct sock {
    struct sock_common __sk_common;
} __attribute__((preserve_access_index));

struct iovec { void *iov_base; unsigned long iov_len; };
struct iov_iter {
    unsigned long iov_offset;
    const struct iovec *iov;
    unsigned long nr_segs;
} __attribute__((preserve_access_index));
struct msghdr { void *msg_name; struct iov_iter msg_iter; } __attribute__((preserve_access_index));

// The iov_iter of kernel 6.4+ and of RHEL 9's 5.14: `iov` is `__iov`, and a
// single-buffer send or receive is ITER_UBUF, a plain user pointer. CO-RE
// picks the layout the running kernel has.
struct iov_iter___v6 {
    __u8 iter_type;
    unsigned long iov_offset;
    const struct iovec *__iov;
    void *ubuf;
    unsigned long nr_segs;
} __attribute__((preserve_access_index));
enum iter_type___v6 { ITER_IOVEC = 0, ITER_UBUF = 6 };
#define FIELD_EXISTS 2
#define ENUM_VALUE 1

// x86_64 struct pt_regs.
struct pt_regs {
    unsigned long r15, r14, r13, r12, bp, bx, r11, r10, r9, r8, ax, cx, dx, si, di, orig_ax, ip, cs, flags, sp, ss;
};

#define ROLE_UNKNOWN 0
#define ROLE_CLIENT 1
#define ROLE_SERVER 2

struct flow {
    __u64 tx_bytes;
    __u64 rx_bytes;
    __u64 retransmits;
    __u64 opened_ns;
    __u64 closed_ns;
    // Request/response exchanges: a client's send until the first data
    // back, a server's receive until its first send.
    __u64 requests;
    __u64 latency_ns;
    __u64 mark_ns;
    __u32 tgid;
    __u16 family;
    __u16 lport;
    __u16 rport;
    __u8 role;
    __u8 phase; // 0 idle, 1 client waiting for a reply, 2 server working on a request
    __u8 laddr[16];
    __u8 raddr[16];
    __u8 http_enabled; // payload capture on: a protocol was recognised
    __u8 protocol;     // PROTO_* once recognised
    __u8 attempts;     // recognition tries left unused; capped by MAX_ATTEMPTS
    // A connect that ended SYN_SENT -> CLOSE (refused, timed out, unreachable).
    // A socket fails to connect at most once, so the count is 0 or 1; it
    // takes the byte the struct already padded, so its size is unchanged.
    __u8 connect_failed;
};

#define PROTO_HTTP 1
#define PROTO_PGSQL 2
#define PROTO_REDIS 3
#define PROTO_KAFKA 4
#define PROTO_MYSQL 5
#define PROTO_DNS 6
#define PROTO_AMQP 7
#define PROTO_HTTP2 8
#define MAX_ATTEMPTS 32

_Static_assert(sizeof(struct flow) == 112, "flow must match Rust RawFlow");

// One entry per socket; the agent deletes closed ones after reading them.
struct bpf_map_def SEC("maps") flows = {
    .type = BPF_MAP_TYPE_LRU_HASH,
    .key_size = sizeof(__u64),
    .value_size = sizeof(struct flow),
    .max_entries = 32768,
};

// Closed sockets, moved out of `flows` when they close so a new socket at
// the same address cannot overwrite their last counters before the agent
// reads them (every 30 s, while short connections reuse addresses within
// seconds). The agent deletes each entry once read.
struct closed_key {
    __u64 socket;
    __u64 opened_ns;
};
struct bpf_map_def SEC("maps") closed_flows = {
    .type = BPF_MAP_TYPE_LRU_HASH,
    .key_size = sizeof(struct closed_key),
    .value_size = sizeof(struct flow),
    .max_entries = 16384,
};

struct send_call {
    struct sock *sk;
    const struct iovec *iov;
    __u64 offset;
    __u64 nr_segs;
    struct msghdr *msg;
    void *ubuf; // ITER_UBUF: the one buffer, in place of iov
    __u64 start_ns; // when the call entered the kernel
    __u32 thread; // the calling thread (pid_tgid low half), taken once at entry
};

struct bpf_map_def SEC("maps") sends = {
    .type = BPF_MAP_TYPE_HASH,
    .key_size = sizeof(__u64),
    .value_size = sizeof(struct send_call),
    .max_entries = 8192,
};

struct bpf_map_def SEC("maps") receives = {
    .type = BPF_MAP_TYPE_HASH, .key_size = sizeof(__u64),
    .value_size = sizeof(struct send_call), .max_entries = 8192,
};

#define HTTP_CAPTURE 4096
struct http_event {
    __u64 socket;
    __u64 at_ns;
    struct flow flow;
    __u32 total;
    __u32 captured;
    __u8 direction; // 0 receive, 1 send, 2 socket close
    __u8 reserved[3];
    __u32 tid; // the calling thread (pid_tgid low half); 0 on close events
    __u8 data[HTTP_CAPTURE];
};
_Static_assert(__builtin_offsetof(struct http_event, data) == 144, "HTTP event ABI");
struct bpf_map_def SEC("maps") http_scratch = {
    .type = BPF_MAP_TYPE_PERCPU_ARRAY, .key_size = sizeof(__u32),
    .value_size = sizeof(struct http_event), .max_entries = 1,
};
struct bpf_map_def SEC("maps") http_events = {
    .type = BPF_MAP_TYPE_PERF_EVENT_ARRAY, .key_size = sizeof(__u32),
    .value_size = sizeof(__u32), .max_entries = 0,
};

// Written by the agent: stream byte counters up to which a socket carries
// body bytes whose framing is already known. Those events go out without a
// payload, so large bodies cost a 144-byte record instead of a 4 KiB copy.
struct http_skip {
    __u64 tx_until;
    __u64 rx_until;
};
struct bpf_map_def SEC("maps") http_skip = {
    .type = BPF_MAP_TYPE_LRU_HASH, .key_size = sizeof(__u64),
    .value_size = sizeof(struct http_skip), .max_entries = 4096,
};
// Each HTTP stream's own byte offsets, advanced only where its payload is
// captured, so the agent can tell a gap in the capture from the TCP byte
// counters (which other read paths, peeks and splices also move).
struct http_seq {
    __u64 tx;
    __u64 rx;
};
struct bpf_map_def SEC("maps") http_seqs = {
    .type = BPF_MAP_TYPE_LRU_HASH, .key_size = sizeof(__u64),
    .value_size = sizeof(struct http_seq), .max_entries = 32768,
};
// TLS. tcp_sendmsg/tcp_recvmsg see ciphertext, so OpenSSL's plaintext is
// read where it enters SSL_write and leaves SSL_read (and their _ex forms),
// uprobes the agent attaches to each libssl it finds. The socket is the one
// a tcp_* call made inside that SSL call used, else the one the same SSL
// object used before (a read served from OpenSSL's own buffer reaches no
// tcp_recvmsg). A socket seen under an SSL call is TLS from then on: its
// ciphertext is no longer captured, the plaintext is, on the same stream.
struct ssl_call {
    __u64 ssl;
    __u64 buf;
    __u64 done; // SSL_*_ex: where the byte count goes
    __u64 sk;
    __u64 start_ns;
    __u64 go; // Go's crypto/tls: the goroutine, which may return on another thread
};
struct bpf_map_def SEC("maps") ssl_writes = {
    .type = BPF_MAP_TYPE_HASH, .key_size = sizeof(__u64),
    .value_size = sizeof(struct ssl_call), .max_entries = 8192,
};
struct bpf_map_def SEC("maps") ssl_reads = {
    .type = BPF_MAP_TYPE_HASH, .key_size = sizeof(__u64),
    .value_size = sizeof(struct ssl_call), .max_entries = 8192,
};
// An SSL object, Go tls.Conn or goroutine is a user-space address: the same
// value in two processes is two different things (every Go heap starts at
// 0xc000000000), so the process is part of the key. Without it a host daemon's
// TLS plaintext was told as another pod's socket's (agent 0.16.3).
struct ssl_key {
    __u64 ptr;
    __u32 tgid;
    __u32 extra; // go_calls: the direction
};
struct bpf_map_def SEC("maps") ssl_socks = {
    .type = BPF_MAP_TYPE_LRU_HASH, .key_size = sizeof(struct ssl_key),
    .value_size = sizeof(__u64), .max_entries = 16384,
};
struct bpf_map_def SEC("maps") go_calls = {
    .type = BPF_MAP_TYPE_HASH, .key_size = sizeof(struct ssl_key),
    .value_size = sizeof(struct ssl_call), .max_entries = 8192,
};
// Node.js runs OpenSSL on memory buffers: libuv sends what SSL_write or the
// handshake produced right after, on the same thread, so an SSL object that
// knows no socket yet takes the next send its thread makes, if it is soon.
struct ssl_pending {
    __u64 ssl;
    __u64 at_ns;
    // Plaintext bytes of the SSL_write that left it unbound (0: a handshake
    // or a read). Several TLS connections share the event loop's thread, so
    // the next send may be another connection's: it binds only a send the
    // size of this write's records.
    __u64 len;
};
struct bpf_map_def SEC("maps") ssl_unbound = {
    .type = BPF_MAP_TYPE_HASH, .key_size = sizeof(__u64),
    .value_size = sizeof(struct ssl_pending), .max_entries = 8192,
};
struct bpf_map_def SEC("maps") ssl_handshakes = {
    .type = BPF_MAP_TYPE_HASH, .key_size = sizeof(__u64),
    .value_size = sizeof(__u64), .max_entries = 8192,
};
struct bpf_map_def SEC("maps") tls_socks = {
    .type = BPF_MAP_TYPE_LRU_HASH, .key_size = sizeof(__u64),
    .value_size = sizeof(__u8), .max_entries = 16384,
};
// A flow is keyed by the socket's kernel address. When a close goes unseen,
// the kernel can give that memory to another process's new socket, which
// would then add its bytes and plaintext to the old connection (a node
// agent's requests showed up on a pod's TLS connection). The peer and ports
// say whether the entry is still this socket.
static __always_inline int same_socket(struct flow *f, struct sock *sk) {
    unsigned short family = 0;
    __u16 lport = 0;
    __be16 rport = 0;
    __u32 raddr = 0;
    bpf_probe_read(&family, sizeof(family), &sk->__sk_common.skc_family);
    bpf_probe_read(&lport, sizeof(lport), &sk->__sk_common.skc_num);
    bpf_probe_read(&rport, sizeof(rport), &sk->__sk_common.skc_dport);
    if (family == 2) {
        bpf_probe_read(&raddr, 4, &sk->__sk_common.skc_daddr);
    } else {
        bpf_probe_read(&raddr, 4, (char *)&sk->__sk_common.skc_v6_daddr + 12);
    }
    __u32 stored = 0;
    __builtin_memcpy(&stored, family == 2 ? &f->raddr[0] : &f->raddr[12], 4);
    return family == f->family && lport == f->lport && (__u16)((rport >> 8) | (rport << 8)) == f->rport && raddr == stored;
}

static __always_inline struct flow *get_flow(struct sock *sk, int create) {
    __u64 key = (__u64)sk;
    struct flow *f = bpf_map_lookup_elem(&flows, &key);
    // A socket still connecting has no peer port yet: its entry stands.
    int stale = f && !f->closed_ns && f->rport && !same_socket(f, sk);
    if (stale && !create)
        return 0;
    if (!stale && ((f && !f->closed_ns) || !create))
        return f;
    struct flow n = {};
    unsigned short family = 0;
    bpf_probe_read(&family, sizeof(family), &sk->__sk_common.skc_family);
    if (family != 2 && family != 10)
        return 0;
    n.family = family;
    __u16 lport = 0;
    __be16 rport = 0;
    bpf_probe_read(&lport, sizeof(lport), &sk->__sk_common.skc_num);
    bpf_probe_read(&rport, sizeof(rport), &sk->__sk_common.skc_dport);
    n.lport = lport;
    n.rport = (__u16)((rport >> 8) | (rport << 8));
    // Existing sockets have no establishment event; infer until one is seen.
    n.role = n.lport < n.rport ? ROLE_SERVER : ROLE_CLIENT;
    if (family == 2) {
        bpf_probe_read(n.laddr, 4, &sk->__sk_common.skc_rcv_saddr);
        bpf_probe_read(n.raddr, 4, &sk->__sk_common.skc_daddr);
    } else {
        bpf_probe_read(n.laddr, 16, &sk->__sk_common.skc_v6_rcv_saddr);
        bpf_probe_read(n.raddr, 16, &sk->__sk_common.skc_v6_daddr);
    }
    n.opened_ns = bpf_ktime_get_ns();
#ifndef ARTEMIS_HTTP_OFF
    // A reused socket address must not inherit the old stream's skip range.
    bpf_map_delete_elem(&http_skip, &key);
    bpf_map_delete_elem(&http_seqs, &key);
    bpf_map_delete_elem(&tls_socks, &key);
#endif
    // A socket address can be reused before userspace drains its closed entry.
    bpf_map_update_elem(&flows, &key, &n, f ? BPF_ANY : BPF_NOEXIST);
    return bpf_map_lookup_elem(&flows, &key);
}

static __always_inline void own(struct flow *f) {
    if (!f->tgid)
        f->tgid = bpf_get_current_pid_tgid() >> 32;
}

static __always_inline struct send_call stream_call(struct pt_regs *ctx) {
    struct send_call call = {.sk = (struct sock *)ctx->di, .msg = (struct msghdr *)ctx->si,
                             .start_ns = bpf_ktime_get_ns(), .thread = (__u32)bpf_get_current_pid_tgid()};
#ifndef ARTEMIS_HTTP_OFF
    struct msghdr *msg = call.msg;
    if (!msg) return call;
#ifndef ARTEMIS_BPF_TEST
    struct iov_iter___v6 *it = (void *)&msg->msg_iter;
    if (__builtin_preserve_field_info(it->__iov, FIELD_EXISTS)) {
        __u8 type = 0;
        bpf_probe_read(&type, sizeof(type), &it->iter_type);
        bpf_probe_read(&call.offset, sizeof(call.offset), &it->iov_offset);
        if (type == __builtin_preserve_enum_value(*(typeof(enum iter_type___v6) *)ITER_UBUF, ENUM_VALUE)) {
            bpf_probe_read(&call.ubuf, sizeof(call.ubuf), &it->ubuf);
            call.nr_segs = 1;
        } else if (type == __builtin_preserve_enum_value(*(typeof(enum iter_type___v6) *)ITER_IOVEC, ENUM_VALUE)) {
            bpf_probe_read(&call.iov, sizeof(call.iov), &it->__iov);
            bpf_probe_read(&call.nr_segs, sizeof(call.nr_segs), &it->nr_segs);
        }
        return call;
    }
    if (!__builtin_preserve_field_info(msg->msg_iter.iov, FIELD_EXISTS)) return call;
#endif
    bpf_probe_read(&call.iov, sizeof(call.iov), &msg->msg_iter.iov);
    bpf_probe_read(&call.offset, sizeof(call.offset), &msg->msg_iter.iov_offset);
    bpf_probe_read(&call.nr_segs, sizeof(call.nr_segs), &msg->msg_iter.nr_segs);
#endif
    return call;
}

#ifndef ARTEMIS_HTTP_OFF
static __always_inline int http_prefix(const __u8 *b, __u64 n) {
    if (n < 4) return b[0] == 'G' || b[0] == 'H' || b[0] == 'P' || b[0] == 'D' || b[0] == 'O' || b[0] == 'T' || b[0] == 'C';
    return (b[0]=='H' && b[1]=='T' && b[2]=='T' && b[3]=='P')
        || (b[0]=='G' && b[1]=='E' && b[2]=='T' && b[3]==' ')
        || (b[0]=='P' && b[1]=='O' && b[2]=='S' && b[3]=='T')
        || (b[0]=='H' && b[1]=='E' && b[2]=='A' && b[3]=='D')
        || (b[0]=='P' && b[1]=='U' && b[2]=='T' && b[3]==' ')
        || (b[0]=='D' && b[1]=='E' && b[2]=='L' && b[3]=='E')
        || (b[0]=='O' && b[1]=='P' && b[2]=='T' && b[3]=='I')
        || (b[0]=='P' && b[1]=='A' && b[2]=='T' && b[3]=='C')
        || (b[0]=='T' && b[1]=='R' && b[2]=='A' && b[3]=='C')
        || (b[0]=='C' && b[1]=='O' && b[2]=='N' && b[3]=='N');
}

static __always_inline __u32 be32(const __u8 *b) { return ((__u32)b[0] << 24) | ((__u32)b[1] << 16) | ((__u32)b[2] << 8) | b[3]; }
static __always_inline __u16 be16(const __u8 *b) { return ((__u16)b[0] << 8) | b[1]; }
static __always_inline __u64 word(const __u8 *b) { __u64 w; __builtin_memcpy(&w, b, 8); return w; }
static __always_inline int alpha(__u8 c) { return (c >= 'A' && c <= 'Z') || (c >= 'a' && c <= 'z'); }
static __always_inline int digit(__u8 c) { return c >= '0' && c <= '9'; }

// Recognises a protocol from the first bytes of a send or receive (n of
// them read into b, total the call's size). Sets *request when those bytes
// are a request, so the socket's role follows from the direction (-1: not
// known, the role stays as the connection's establishment set it). The rules
// follow Pixie's protocol inference: each needs a whole, well-formed message
// header, so arbitrary binary rarely matches.
static __always_inline int infer(const __u8 *b, __u64 n, __u64 total, int *request) {
    if (n >= 4 && http_prefix(b, n)) {
        *request = !(b[0] == 'H' && b[1] == 'T' && b[2] == 'T' && b[3] == 'P');
        return PROTO_HTTP;
    }
    // HTTP/2: the client's connection preface, or (below, for a connection
    // followed from its middle) a whole SETTINGS, PING or WINDOW_UPDATE
    // frame on stream 0, or one whole HEADERS frame; which side sent such a
    // frame is not known from it, so the role stays.
    if (n >= 16 && word(b) == 0x5448202a20495250ULL && word(b + 8) == 0x0a0d302e322f5054ULL) { *request = 1; return PROTO_HTTP2; }
    if (n < 6) return 0;
    // PostgreSQL: a startup message, a simple query, or the fixed-size
    // ParseComplete / BindComplete / ReadyForQuery replies.
    if (n >= 8 && be32(b + 4) == 0x00030000 && be32(b) >= 8 && be32(b) <= 10240) { *request = 1; return PROTO_PGSQL; }
    if (b[0] == 'Q' && be32(b + 1) + 1 == total && be32(b + 1) > 5 && alpha(b[5])) { *request = 1; return PROTO_PGSQL; }
    if ((b[0] == '1' || b[0] == '2') && be32(b + 1) == 4) { *request = 0; return PROTO_PGSQL; }
    if (b[0] == 'Z' && be32(b + 1) == 5 && (b[5] == 'I' || b[5] == 'T' || b[5] == 'E')) { *request = 0; return PROTO_PGSQL; }
    // Redis: a command is an array of bulk strings, "*<n>\r\n$".
    if (b[0] == '*' && digit(b[1]) && ((b[2] == '\r' && b[3] == '\n' && b[4] == '$') || (digit(b[2]) && b[3] == '\r' && b[4] == '\n' && b[5] == '$'))) { *request = 1; return PROTO_REDIS; }
    // MySQL: a whole command packet, sequence 0, in one call.
    {
        __u32 len = b[0] | ((__u32)b[1] << 8) | ((__u32)b[2] << 16);
        __u8 cmd = b[4];
        if (b[3] == 0 && len >= 1 && len + 4 == total && (cmd == 0x03 || cmd == 0x16 || cmd == 0x17 || cmd == 0x0e || cmd == 0x02 || cmd == 0x19)) { *request = 1; return PROTO_MYSQL; }
    }
    // Kafka: size, api key, version, correlation id and client id length,
    // the whole request in one call.
    if (n >= 14) {
        __u32 size = be32(b);
        __u16 key = be16(b + 4), version = be16(b + 6);
        __s16 client = (__s16)be16(b + 12);
        if (size + 4 == total && size >= 10 && size < (1 << 24) && key <= 74 && version <= 20 && !(b[8] & 0x80) && client >= -1 && client <= 255) { *request = 1; return PROTO_KAFKA; }
    }
    // AMQP 0-9-1: the client's protocol header, or one whole method frame
    // (type 1, size, class, method) of a connection already open; which
    // side sent a method frame is not known from it, so the role stays.
    if (n >= 8 && b[0] == 'A' && b[1] == 'M' && b[2] == 'Q' && b[3] == 'P' && b[4] == 0 && b[5] == 0 && b[6] == 9) { *request = 1; return PROTO_AMQP; }
    if (n >= 11 && b[0] == 1 && be32(b + 3) + 8 == total) {
        __u16 class = be16(b + 7), method = be16(b + 9);
        if ((class == 10 || class == 20 || class == 40 || class == 50 || class == 60 || class == 85 || class == 90) && method && method <= 120) { *request = -1; return PROTO_AMQP; }
    }
    // Last, so the stricter rules above win.
    if (n >= 9) {
        __u32 len = ((__u32)b[0] << 16) | ((__u32)b[1] << 8) | b[2];
        __u32 type = b[3], flags = b[4];
        __u32 stream = be32(b + 5) & 0x7fffffff;
        // Short-circuit chains only: BPF has no set-on-condition, so a
        // condition used as a value is a branch whose paths never merge.
        if (type == 4 && !stream && len + 9 <= total && ((!flags && len && len % 6 == 0) || (flags == 1 && !len))) goto h2;
        if (type == 6 && !stream && len == 8 && flags <= 1 && total >= 17) goto h2;
        if (type == 8 && len == 4 && !flags && total >= 13 && n >= 13 && (be32(b + 9) & 0x7fffffff)) goto h2;
        if (type == 1 && stream && len && !(flags & ~0x2dU) && len + 9 == total) goto h2;
    }
    return 0;
h2:
    *request = -1;
    return PROTO_HTTP2;
}

static __always_inline void http_part(void *ctx, struct flow *f, struct send_call *call, const void *src, __u64 part, __u64 progress, __u64 base, __u8 direction) {
    __u32 zero = 0;
    struct http_event *e = bpf_map_lookup_elem(&http_scratch, &zero);
    if (!e || !f->http_enabled) return;
    __u64 copied = part > HTTP_CAPTURE - 1 ? HTTP_CAPTURE - 1 : part;
    // The verifier needs this bound after LLVM merges/spills the clamp.
#ifdef ARTEMIS_BPF_TEST
    copied &= HTTP_CAPTURE - 1;
#else
    __asm__ volatile("%0 &= 4095" : "+r"(copied));
#endif
    if (copied && bpf_probe_read(e->data, copied, src)) copied = 0;
    e->socket = (__u64)call->sk;
    // A send is timed when it entered the kernel: a multi-threaded client
    // (Go's net/http) can read the response on another thread before the
    // sending thread's return probe runs, and the agent orders by time.
    e->at_ns = direction && call->start_ns ? call->start_ns : bpf_ktime_get_ns();
    e->flow = *f;
    // The event's byte counter is the stream offset after its last byte.
    if (direction) e->flow.tx_bytes = base + progress + part;
    else e->flow.rx_bytes = base + progress + part;
    e->total = part > 0xffffffffULL ? 0xffffffffU : part;
    e->captured = copied;
    e->direction = direction;
    __builtin_memset(e->reserved, 0, sizeof(e->reserved));
    // One aligned store of a value taken at entry: a helper call here, in
    // the per-segment loop, pushed on_sendmsg_return past 6.12's 1M-insn limit.
    e->tid = call->thread;
    // Bounded again at the call: 5.4's verifier loses the earlier clamp
    // where the failed-read path merges.
#ifndef ARTEMIS_BPF_TEST
    __asm__ volatile("%0 &= 4095" : "+r"(copied));
#endif
    bpf_perf_event_output(ctx, &http_events, 0xffffffffULL, e, 144 + copied);
}

// The call's i-th buffer. An ITER_UBUF call has one, as long as the call.
static __always_inline long segment(struct send_call *call, int i, struct iovec *io) {
    if (call->ubuf) {
        if (i) return -1;
        io->iov_base = call->ubuf;
        io->iov_len = ~0UL >> 1;
        return 0;
    }
    return bpf_probe_read(io, sizeof(*io), &call->iov[i]);
}

// Recognises the protocol from the call's first segment, once per call, so
// the verifier sees one copy of infer() per program.
static __always_inline int recognise(struct flow *f, struct send_call *call, __u64 total, __u8 direction) {
    __u32 zero = 0;
    struct http_event *e = bpf_map_lookup_elem(&http_scratch, &zero);
    if (!e || f->attempts >= MAX_ATTEMPTS) return 0;
    struct iovec io = {};
    if (segment(call, 0, &io) || call->offset >= io.iov_len) return 0;
    __u64 part = io.iov_len - call->offset;
    if (part > total) part = total;
    const void *src = (char *)io.iov_base + call->offset;
    f->attempts++;
    long failed;
    __u64 n;
    if (part >= 16) { n = 16; failed = bpf_probe_read(e->data, 16, src); }
    else if (part >= 8) { n = 8; failed = bpf_probe_read(e->data, 8, src); }
    else if (part >= 4) { n = 4; failed = bpf_probe_read(e->data, 4, src); }
    else return 0;
    int request = 0;
    int proto = failed ? 0 : infer(e->data, n, part, &request);
    if (!proto) return 0;
    f->protocol = proto;
    if (request >= 0)
        f->role = (request ? direction : !direction) ? ROLE_CLIENT : ROLE_SERVER;
    f->http_enabled = 1;
    return 1;
}

static __always_inline void capture_http(void *ctx, struct flow *f, struct send_call *call, __u64 total, __u8 direction) {
    if ((!call->iov && !call->ubuf) || !total) return;
    if (!f->http_enabled && !recognise(f, call, total, direction)) return;
    __u64 key = (__u64)call->sk;
    __u64 base = 0;
    struct http_seq *seq = 0;
    if (f->http_enabled) {
        seq = bpf_map_lookup_elem(&http_seqs, &key);
        if (seq) base = direction ? seq->tx : seq->rx;
        struct http_skip *skip = bpf_map_lookup_elem(&http_skip, &key);
        if (skip && base + total <= (direction ? skip->tx_until : skip->rx_until)) {
            http_part(ctx, f, call, 0, total, 0, base, direction);
            goto advance;
        }
    }
    __u64 progress = 0;
#pragma unroll
    for (int i = 0; i < 4; i++) {
        if ((__u64)i >= call->nr_segs || progress >= total) break;
        struct iovec io = {};
        if (segment(call, i, &io)) break;
        __u64 offset = i == 0 ? call->offset : 0;
        if (offset >= io.iov_len) continue;
        __u64 part = io.iov_len - offset;
        if (part > total - progress) part = total - progress;
        http_part(ctx, f, call, (char *)io.iov_base + offset, part, progress, base, direction);
        progress += part;
    }
    // A missing iovec must invalidate the stream instead of being silently skipped.
    if (progress < total && f->http_enabled)
        http_part(ctx, f, call, 0, total - progress, progress, base, direction);
advance:
    if (!f->http_enabled) return;
    if (!seq) {
        // A stream's offsets start at its first captured event.
        struct http_seq n = {};
        bpf_map_update_elem(&http_seqs, &key, &n, BPF_NOEXIST);
        seq = bpf_map_lookup_elem(&http_seqs, &key);
        if (!seq) return;
    }
    if (direction) __sync_fetch_and_add(&seq->tx, total);
    else __sync_fetch_and_add(&seq->rx, total);
}

static __always_inline int is_tls(struct sock *sk) {
    __u64 key = (__u64)sk;
    return bpf_map_lookup_elem(&tls_socks, &key) != 0;
}

static __always_inline void ssl_bind(__u64 conn, struct sock *sk);

// Called from a tcp_* kprobe: if this thread is inside an SSL call, the
// socket is that call's.
static __always_inline void ssl_note(void *calls, __u64 tid, struct sock *sk) {
    struct ssl_call *c = bpf_map_lookup_elem(calls, &tid);
    if (!c) return;
    __u64 key = (__u64)sk;
    __u64 conn = c->ssl;
    if (c->go) {
        // Taken once, and only fresh: the goroutine may have left this
        // thread, which then runs other goroutines' calls.
        int fresh = bpf_ktime_get_ns() - c->start_ns < 100000000ULL;
        bpf_map_delete_elem(calls, &tid);
        if (!fresh) return;
    } else {
        c->sk = key;
    }
    ssl_bind(conn, sk);
}

static __always_inline void ssl_bind(__u64 conn, struct sock *sk) {
    __u64 key = (__u64)sk;
    struct ssl_key sk_key = {.ptr = conn, .tgid = bpf_get_current_pid_tgid() >> 32};
    bpf_map_update_elem(&ssl_socks, &sk_key, &key, BPF_ANY);
    if (bpf_map_lookup_elem(&tls_socks, &key)) return;
    // Made first: a new flow clears the socket's TLS mark.
    struct flow *f = get_flow(sk, 1);
    if (!f) return;
    // Ciphertext may have used up the recognition tries.
    if (!f->http_enabled) f->attempts = 0;
    __u8 one = 1;
    bpf_map_update_elem(&tls_socks, &key, &one, BPF_ANY);
}

// An SSL call that ended knowing no socket: the thread's next send binds it.
static __always_inline void ssl_wait(__u64 tid, __u64 conn, __u64 len) {
    struct ssl_key sk_key = {.ptr = conn, .tgid = tid >> 32};
    if (!conn || bpf_map_lookup_elem(&ssl_socks, &sk_key)) return;
    struct ssl_pending p = {.ssl = conn, .at_ns = bpf_ktime_get_ns(), .len = len};
    bpf_map_update_elem(&ssl_unbound, &tid, &p, BPF_ANY);
}

// From tcp_sendmsg's kprobe.
static __always_inline void ssl_send(__u64 tid, struct sock *sk, __u64 size) {
    struct ssl_pending *p = bpf_map_lookup_elem(&ssl_unbound, &tid);
    if (!p) return;
    struct ssl_pending saved = *p;
    bpf_map_delete_elem(&ssl_unbound, &tid);
    // A record adds at most 96 bytes (header, nonce, tag or MAC and padding)
    // per 16 KiB of plaintext.
    if (saved.len && (size < saved.len || size > saved.len + ((saved.len >> 14) + 1) * 96)) return;
    if (bpf_ktime_get_ns() - saved.at_ns < 5000000ULL) ssl_bind(saved.ssl, sk);
}

// int SSL_do_handshake(SSL *)
SEC("uprobe/SSL_do_handshake") int on_ssl_handshake(struct pt_regs *ctx) {
    __u64 tid = bpf_get_current_pid_tgid(), conn = ctx->di;
    bpf_map_update_elem(&ssl_handshakes, &tid, &conn, BPF_ANY);
    return 0;
}
SEC("uretprobe/SSL_do_handshake") int on_ssl_handshake_return(struct pt_regs *ctx) {
    (void)ctx;
    __u64 tid = bpf_get_current_pid_tgid();
    __u64 *conn = bpf_map_lookup_elem(&ssl_handshakes, &tid);
    if (!conn) return 0;
    __u64 saved = *conn;
    bpf_map_delete_elem(&ssl_handshakes, &tid);
    ssl_wait(tid, saved, 0);
    return 0;
}

static __always_inline int ssl_enter(struct pt_regs *ctx, void *calls, int ex) {
    __u64 tid = bpf_get_current_pid_tgid();
    struct ssl_call c = {.ssl = ctx->di, .buf = ctx->si, .done = ex ? ctx->cx : 0, .start_ns = bpf_ktime_get_ns()};
    bpf_map_update_elem(calls, &tid, &c, BPF_ANY);
    return 0;
}

static __always_inline int ssl_emit(struct pt_regs *ctx, struct ssl_call *c, long n, __u8 direction);

static __always_inline int ssl_return(struct pt_regs *ctx, void *calls, int ex, __u8 direction) {
    __u64 tid = bpf_get_current_pid_tgid();
    struct ssl_call *c = bpf_map_lookup_elem(calls, &tid);
    if (!c) return 0;
    struct ssl_call saved = *c;
    bpf_map_delete_elem(calls, &tid);
    long n = (int)ctx->ax;
    if (ex) {
        // SSL_*_ex return 1 and store the count; SSL_read/SSL_write return it.
        __u64 done = 0;
        if (n != 1 || !saved.done || bpf_probe_read(&done, sizeof(done), (void *)saved.done)) n = 0;
        else n = (long)done;
    }
    if (!saved.sk) ssl_wait(tid, saved.ssl, direction && n > 0 ? (__u64)n : 0);
    return ssl_emit(ctx, &saved, n, direction);
}

static __always_inline int ssl_emit(struct pt_regs *ctx, struct ssl_call *c, long n, __u8 direction) {
    struct ssl_call saved = *c;
    if (n <= 0 || !saved.buf) return 0;
    __u64 sk = saved.sk;
    __u32 tgid = bpf_get_current_pid_tgid() >> 32;
    if (!sk) {
        struct ssl_key sk_key = {.ptr = saved.ssl, .tgid = tgid};
        __u64 *known = bpf_map_lookup_elem(&ssl_socks, &sk_key);
        if (!known) return 0;
        sk = *known;
    }
    struct flow *f = get_flow((struct sock *)sk, 0);
    if (!f || f->closed_ns) return 0;
    // Plaintext is only ever another process's socket by mistake.
    if (f->tgid && f->tgid != tgid) return 0;
    struct send_call call = {.sk = (struct sock *)sk, .ubuf = (void *)saved.buf, .nr_segs = 1, .start_ns = saved.start_ns,
                             .thread = (__u32)bpf_get_current_pid_tgid()};
    capture_http(ctx, f, &call, (__u64)n, direction);
    return 0;
}

// int SSL_write(SSL *, const void *, int), int SSL_read(SSL *, void *, int),
// int SSL_write_ex/SSL_read_ex(SSL *, void *, size_t, size_t *)
SEC("uprobe/SSL_write") int on_ssl_write(struct pt_regs *ctx) { return ssl_enter(ctx, &ssl_writes, 0); }
SEC("uretprobe/SSL_write") int on_ssl_write_return(struct pt_regs *ctx) { return ssl_return(ctx, &ssl_writes, 0, 1); }
SEC("uprobe/SSL_write_ex") int on_ssl_write_ex(struct pt_regs *ctx) { return ssl_enter(ctx, &ssl_writes, 1); }
SEC("uretprobe/SSL_write_ex") int on_ssl_write_ex_return(struct pt_regs *ctx) { return ssl_return(ctx, &ssl_writes, 1, 1); }
SEC("uprobe/SSL_read") int on_ssl_read(struct pt_regs *ctx) { return ssl_enter(ctx, &ssl_reads, 0); }
SEC("uretprobe/SSL_read") int on_ssl_read_return(struct pt_regs *ctx) { return ssl_return(ctx, &ssl_reads, 0, 0); }
SEC("uprobe/SSL_read_ex") int on_ssl_read_ex(struct pt_regs *ctx) { return ssl_enter(ctx, &ssl_reads, 1); }
SEC("uretprobe/SSL_read_ex") int on_ssl_read_ex_return(struct pt_regs *ctx) { return ssl_return(ctx, &ssl_reads, 1, 0); }

// Go's func (c *crypto/tls.Conn) Write/Read(b []byte) (int, error), register
// ABI: c in ax, b in bx (pointer) and cx (length), n back in ax, the
// goroutine in r14. The return probes sit on each RET (the agent finds them):
// a uretprobe's return address breaks when Go moves the stack. The tid entry
// lets the tcp_* call made on the way learn the socket; the goroutine's
// entry carries the call to its return, on whichever thread that is.
static __always_inline int go_enter(struct pt_regs *ctx, void *calls, __u8 direction) {
    __u64 tid = bpf_get_current_pid_tgid();
    __u64 g = ctx->r14;
    if (!g) return 0;
    struct ssl_call c = {.ssl = ctx->ax, .buf = ctx->bx, .start_ns = bpf_ktime_get_ns(), .go = g};
    bpf_map_update_elem(calls, &tid, &c, BPF_ANY);
    struct ssl_key key = {.ptr = g, .tgid = tid >> 32, .extra = direction};
    bpf_map_update_elem(&go_calls, &key, &c, BPF_ANY);
    return 0;
}

static __always_inline int go_return(struct pt_regs *ctx, void *calls, __u8 direction) {
    __u64 tid = bpf_get_current_pid_tgid();
    struct ssl_key key = {.ptr = ctx->r14, .tgid = tid >> 32, .extra = direction};
    struct ssl_call *c = bpf_map_lookup_elem(&go_calls, &key);
    if (!c) return 0;
    struct ssl_call saved = *c;
    bpf_map_delete_elem(&go_calls, &key);
    // A read served from Go's own buffer made no tcp_* call to take it.
    struct ssl_call *left = bpf_map_lookup_elem(calls, &tid);
    if (left && left->go == saved.go) bpf_map_delete_elem(calls, &tid);
    return ssl_emit(ctx, &saved, (long)ctx->ax, direction);
}

SEC("uprobe/go_tls_write") int on_go_tls_write(struct pt_regs *ctx) { return go_enter(ctx, &ssl_writes, 1); }
SEC("uprobe/go_tls_write_return") int on_go_tls_write_return(struct pt_regs *ctx) { return go_return(ctx, &ssl_writes, 1); }
SEC("uprobe/go_tls_read") int on_go_tls_read(struct pt_regs *ctx) { return go_enter(ctx, &ssl_reads, 0); }
SEC("uprobe/go_tls_read_return") int on_go_tls_read_return(struct pt_regs *ctx) { return go_return(ctx, &ssl_reads, 0); }
#endif

// int tcp_sendmsg(struct sock *sk, struct msghdr *msg, size_t size)
SEC("kprobe/tcp_sendmsg")
int on_sendmsg(struct pt_regs *ctx) {
    __u64 tid = bpf_get_current_pid_tgid();
    struct send_call call = stream_call(ctx);
    bpf_map_update_elem(&sends, &tid, &call, BPF_ANY);
#ifndef ARTEMIS_HTTP_OFF
    ssl_note(&ssl_writes, tid, call.sk);
    ssl_send(tid, call.sk, (__u64)ctx->dx);
#endif
    return 0;
}

// Count accepted bytes, excluding failed sends and the unsent part of a short write.
SEC("kretprobe/tcp_sendmsg")
int on_sendmsg_return(struct pt_regs *ctx) {
    __u64 tid = bpf_get_current_pid_tgid();
    struct send_call *call = bpf_map_lookup_elem(&sends, &tid);
    if (!call)
        return 0;
    struct send_call saved = *call;
    struct sock *sk = saved.sk;
    bpf_map_delete_elem(&sends, &tid);
    // tcp_sendmsg returns int: the upper half of ax is not sign-extended.
    long sent = (int)ctx->ax;
    if (sent <= 0)
        return 0;
    struct flow *f = get_flow(sk, 1);
    if (!f)
        return 0;
    own(f);
    __sync_fetch_and_add(&f->tx_bytes, (__u64)sent);
#ifndef ARTEMIS_HTTP_OFF
    if (!is_tls(sk)) capture_http(ctx, f, &saved, sent, 1);
#endif
    __u64 now = bpf_ktime_get_ns();
    if (f->phase == 2) {
        __sync_fetch_and_add(&f->requests, 1);
        __sync_fetch_and_add(&f->latency_ns, now - f->mark_ns);
        f->phase = 0;
    } else if (f->phase == 0 && f->role != ROLE_SERVER) {
        f->mark_ns = now;
        f->phase = 1;
    }
    return 0;
}

// tcp_recvmsg and udp_recvmsg take (sk, msg, len, nonblock, flags, addr_len)
// through 5.18 and (sk, msg, len, flags, addr_len) from 5.19 (and wherever
// that was backported). The fifth argument is then the addr_len pointer, a
// kernel address no flags value reaches; the flags are the fourth.
static __always_inline int skipped_receive(struct pt_regs *ctx) {
    unsigned long flags = ctx->r8 > 0xffffffffUL ? ctx->cx : ctx->r8;
    // PEEK must not replay the same bytes; OOB/TRUNC/ERRQUEUE are not
    // normal stream data.
    return (flags & (1 | 2 | 32 | 8192)) != 0;
}

#ifndef ARTEMIS_HTTP_OFF
SEC("kprobe/tcp_recvmsg")
int on_recvmsg(struct pt_regs *ctx) {
    if (skipped_receive(ctx)) return 0;
    __u64 tid = bpf_get_current_pid_tgid();
    struct send_call call = stream_call(ctx);
    bpf_map_update_elem(&receives, &tid, &call, BPF_ANY);
    ssl_note(&ssl_reads, tid, call.sk);
    return 0;
}

SEC("kretprobe/tcp_recvmsg")
int on_recvmsg_return(struct pt_regs *ctx) {
    __u64 tid = bpf_get_current_pid_tgid();
    struct send_call *call = bpf_map_lookup_elem(&receives, &tid);
    if (!call) return 0;
    struct send_call saved = *call;
    bpf_map_delete_elem(&receives, &tid);
    long received = (int)ctx->ax; // an int, like tcp_sendmsg's
    if (received <= 0) return 0;
    struct flow *f = get_flow(saved.sk, 1);
    if (f) { own(f); if (!is_tls(saved.sk)) capture_http(ctx, f, &saved, received, 0); }
    return 0;
}
#endif

// DNS over UDP. One UDP socket talks to many peers (a resolver's unconnected
// socket, CoreDNS's listener), so a flow is a socket and one peer, keyed by
// a hash whose top 16 bits are zero: no kernel socket address looks like it.
// Only port 53 is followed. The flow's byte counters move with each
// datagram, so the agent frames them like a stream; UDP has no close, and
// the agent drops a flow that stopped moving.
#define DNS_PORT 53

struct peer {
    __u16 family;
    __u16 port;
    __u8 addr[16];
};

static __always_inline int udp_peer(struct sock *sk, struct msghdr *msg, struct peer *p) {
    void *name = 0;
    if (msg) bpf_probe_read(&name, sizeof(name), &msg->msg_name);
    if (name) {
        __u8 sa[24] = {};
        if (bpf_probe_read(sa, sizeof(sa), name)) return 0;
        p->family = sa[0] | (sa[1] << 8);
        p->port = (sa[2] << 8) | sa[3];
        if (p->family == 2) __builtin_memcpy(p->addr, sa + 4, 4);
        else if (p->family == 10) __builtin_memcpy(p->addr, sa + 8, 16);
        else return 0;
        // A dual-stack socket receives IPv4 as ::ffff:a.b.c.d, but
        // udpv6_sendmsg hands a mapped destination to udp_sendmsg as a
        // sockaddr_in: both directions must land on the same key.
        if (p->family == 10 && !(p->addr[0] | p->addr[1] | p->addr[2] | p->addr[3] | p->addr[4] | p->addr[5] |
                                 p->addr[6] | p->addr[7] | p->addr[8] | p->addr[9]) &&
            p->addr[10] == 0xff && p->addr[11] == 0xff) {
            p->family = 2;
            __builtin_memcpy(p->addr, p->addr + 12, 4);
            __builtin_memset(p->addr + 4, 0, 12);
        }
        return 1;
    }
    __be16 port = 0;
    bpf_probe_read(&p->family, sizeof(p->family), &sk->__sk_common.skc_family);
    bpf_probe_read(&port, sizeof(port), &sk->__sk_common.skc_dport);
    p->port = (port >> 8) | (port << 8);
    if (p->family == 2) bpf_probe_read(p->addr, 4, &sk->__sk_common.skc_daddr);
    else if (p->family == 10) bpf_probe_read(p->addr, 16, &sk->__sk_common.skc_v6_daddr);
    else return 0;
    return p->port != 0;
}

static __always_inline __u64 udp_key(struct sock *sk, struct peer *p) {
    __u64 h = (__u64)sk;
#pragma unroll
    for (int i = 0; i < 16; i += 4) {
        __u32 w = p->addr[i] | (p->addr[i + 1] << 8) | (p->addr[i + 2] << 16) | ((__u32)p->addr[i + 3] << 24);
        h = (h ^ w) * 0x100000001b3ULL;
    }
    h = (h ^ p->port) * 0x100000001b3ULL;
    h &= 0xffffffffffffULL;
    return h ? h : 1;
}

static __always_inline struct flow *udp_flow(struct sock *sk, struct peer *p, __u64 key) {
    struct flow *f = bpf_map_lookup_elem(&flows, &key);
    if (f) return f;
    __u16 lport = 0;
    bpf_probe_read(&lport, sizeof(lport), &sk->__sk_common.skc_num);
    if (lport != DNS_PORT && p->port != DNS_PORT) return 0;
    struct flow n = {};
    n.family = p->family;
    n.lport = lport;
    n.rport = p->port;
    n.role = lport == DNS_PORT ? ROLE_SERVER : ROLE_CLIENT;
    n.protocol = PROTO_DNS;
    __builtin_memcpy(n.raddr, p->addr, 16);
    if (p->family == 2) bpf_probe_read(n.laddr, 4, &sk->__sk_common.skc_rcv_saddr);
    else bpf_probe_read(n.laddr, 16, &sk->__sk_common.skc_v6_rcv_saddr);
    n.opened_ns = bpf_ktime_get_ns();
#ifndef ARTEMIS_HTTP_OFF
    n.http_enabled = 1;
    bpf_map_delete_elem(&http_skip, &key);
    bpf_map_delete_elem(&http_seqs, &key);
#endif
    bpf_map_update_elem(&flows, &key, &n, BPF_NOEXIST);
    return bpf_map_lookup_elem(&flows, &key);
}

static __always_inline void udp_done(void *ctx, struct send_call *call, long bytes, __u8 direction) {
    if (bytes <= 0) return;
    struct peer p = {};
    if (!udp_peer(call->sk, call->msg, &p)) return;
    __u64 key = udp_key(call->sk, &p);
    struct flow *f = udp_flow(call->sk, &p, key);
    if (!f) return;
    own(f);
    if (direction) __sync_fetch_and_add(&f->tx_bytes, (__u64)bytes);
    else __sync_fetch_and_add(&f->rx_bytes, (__u64)bytes);
#ifndef ARTEMIS_HTTP_OFF
    struct send_call c = *call;
    c.sk = (struct sock *)key;
    capture_http(ctx, f, &c, bytes, direction);
#else
    (void)ctx;
#endif
}

// int udp_sendmsg(struct sock *sk, struct msghdr *msg, size_t len), and
// udpv6_sendmsg alike.
SEC("kprobe/udp_sendmsg")
int on_udp_sendmsg(struct pt_regs *ctx) {
    __u64 tid = bpf_get_current_pid_tgid();
    struct send_call call = stream_call(ctx);
    bpf_map_update_elem(&sends, &tid, &call, BPF_ANY);
    return 0;
}

SEC("kretprobe/udp_sendmsg")
int on_udp_sendmsg_return(struct pt_regs *ctx) {
    __u64 tid = bpf_get_current_pid_tgid();
    struct send_call *call = bpf_map_lookup_elem(&sends, &tid);
    if (!call) return 0;
    struct send_call saved = *call;
    bpf_map_delete_elem(&sends, &tid);
    udp_done(ctx, &saved, (int)ctx->ax, 1);
    return 0;
}

// udp_recvmsg: see skipped_receive. The peer's address is in msg_name once
// it returns.
SEC("kprobe/udp_recvmsg")
int on_udp_recvmsg(struct pt_regs *ctx) {
    if (skipped_receive(ctx)) return 0;
    __u64 tid = bpf_get_current_pid_tgid();
    struct send_call call = stream_call(ctx);
    bpf_map_update_elem(&receives, &tid, &call, BPF_ANY);
    return 0;
}

SEC("kretprobe/udp_recvmsg")
int on_udp_recvmsg_return(struct pt_regs *ctx) {
    __u64 tid = bpf_get_current_pid_tgid();
    struct send_call *call = bpf_map_lookup_elem(&receives, &tid);
    if (!call) return 0;
    struct send_call saved = *call;
    bpf_map_delete_elem(&receives, &tid);
    udp_done(ctx, &saved, (int)ctx->ax, 0);
    return 0;
}

// void tcp_cleanup_rbuf(struct sock *sk, int copied)
SEC("kprobe/tcp_cleanup_rbuf")
int on_cleanup_rbuf(struct pt_regs *ctx) {
    int copied = (int)ctx->si;
    if (copied <= 0)
        return 0;
    struct flow *f = get_flow((struct sock *)ctx->di, 1);
    if (!f)
        return 0;
    own(f);
    __sync_fetch_and_add(&f->rx_bytes, (__u64)copied);
#ifndef ARTEMIS_HTTP_OFF
    // tcp_recvmsg calls this once the bytes are in the caller's buffer, so
    // the receive is captured here. Its kretprobe is only the fallback: the
    // kernel skips a kretprobe while maxactive threads already wait inside
    // the function, which blocking readers (databases, thread-per-connection
    // servers) do all the time, and every receive on the node then goes
    // uncaptured.
    __u64 tid = bpf_get_current_pid_tgid();
    struct send_call *call = bpf_map_lookup_elem(&receives, &tid);
    if (call && call->sk == (struct sock *)ctx->di) {
        struct send_call saved = *call;
        bpf_map_delete_elem(&receives, &tid);
        if (!is_tls(saved.sk)) capture_http(ctx, f, &saved, copied, 0);
    }
#endif
    __u64 now = bpf_ktime_get_ns();
    if (f->phase == 1) {
        __sync_fetch_and_add(&f->requests, 1);
        __sync_fetch_and_add(&f->latency_ns, now - f->mark_ns);
        f->phase = 0;
    } else if (f->phase == 0 && f->role == ROLE_SERVER) {
        f->mark_ns = now;
        f->phase = 2;
    }
    return 0;
}

// sock:inet_sock_set_state, read through the kernel's own record type so
// CO-RE places the fields: RHEL 9 adds common_preempt_lazy_count to the
// common header, which moves skaddr from offset 8 to 16.
#ifdef ARTEMIS_BPF_TEST
struct set_state_args {
    __u64 common;
    const void *skaddr;
    int oldstate;
    int newstate;
};
#else
struct trace_event_raw_inet_sock_set_state {
    const void *skaddr;
    int oldstate;
    int newstate;
} __attribute__((preserve_access_index));
#define set_state_args trace_event_raw_inet_sock_set_state
#endif

#define TCP_ESTABLISHED 1
#define TCP_SYN_SENT 2
#define TCP_SYN_RECV 3
#define TCP_CLOSE 7

SEC("tracepoint/sock/inet_sock_set_state")
int on_set_state(struct set_state_args *args) {
    if (args->newstate == TCP_ESTABLISHED) {
        struct flow *f = get_flow((struct sock *)args->skaddr, 1);
        if (f && (args->oldstate == TCP_SYN_SENT || args->oldstate == TCP_SYN_RECV))
            f->role = args->oldstate == TCP_SYN_SENT ? ROLE_CLIENT : ROLE_SERVER;
    } else if (args->newstate == TCP_CLOSE) {
        __u64 key = (__u64)args->skaddr;
        // A connect that never established has no flow yet: make one, so
        // the failure is counted against the pair it was aimed at. No tgid:
        // a refusal or timeout arrives in softirq, where the current task
        // is whoever was interrupted; the agent places the flow by address.
        int failed = args->oldstate == TCP_SYN_SENT;
        struct flow *f = get_flow((struct sock *)args->skaddr, failed);
        if (f && failed) {
            f->role = ROLE_CLIENT;
            f->connect_failed = 1;
        }
        if (f) {
            f->closed_ns = bpf_ktime_get_ns();
            struct closed_key ck = {.socket = key, .opened_ns = f->opened_ns};
            bpf_map_update_elem(&closed_flows, &ck, f, BPF_ANY);
#ifndef ARTEMIS_HTTP_OFF
            if (f->http_enabled) {
                __u32 zero = 0;
                struct http_event *e = bpf_map_lookup_elem(&http_scratch, &zero);
                if (e) {
                    e->socket = (__u64)args->skaddr; e->at_ns = f->closed_ns; e->flow = *f;
                    e->total = 0; e->captured = 0; e->direction = 2;
                    __builtin_memset(e->reserved, 0, sizeof(e->reserved));
                    e->tid = 0;
                    bpf_perf_event_output(args, &http_events, 0xffffffffULL, e, 144);
                }
            }
#endif
            bpf_map_delete_elem(&flows, &key);
        }
    }
    return 0;
}

// int tcp_retransmit_skb(struct sock *sk, struct sk_buff *skb, int segs).
// A kprobe rather than the tcp:tcp_retransmit_skb tracepoint, which killed
// the agent on Ubuntu 22.04's 5.15 kernel when attached through perf events.
SEC("kprobe/tcp_retransmit_skb")
int on_retransmit(struct pt_regs *ctx) {
    struct flow *f = get_flow((struct sock *)ctx->di, 0);
    if (f)
        __sync_fetch_and_add(&f->retransmits, 1);
    return 0;
}

char LICENSE[] SEC("license") = "GPL";
