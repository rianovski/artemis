#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

#define ARTEMIS_BPF_TEST
#define __attribute__(...)
#undef __always_inline
static void *bpf_map_lookup_elem(void *, const void *);
static long bpf_map_update_elem(void *, const void *, const void *, unsigned long long);
static long bpf_map_delete_elem(void *, const void *);
static unsigned long long bpf_ktime_get_ns(void);
static unsigned long long bpf_get_current_pid_tgid(void);
static long bpf_probe_read(void *, unsigned int, const void *);
static long bpf_perf_event_output(void *, void *, unsigned long long, void *, unsigned long long);
#include "flows.bpf.c"

static struct flow saved_flow, saved_closed;
static unsigned saved_closed_count;
static struct send_call saved_send;
static struct send_call saved_recv;
static struct http_event saved_http;
static unsigned http_count;
static __u64 flow_key, send_key, now = 1;
static int has_flow, has_send, has_recv;
#ifndef ARTEMIS_HTTP_OFF
static struct http_seq saved_seq;
static int has_seq;
static struct ssl_call saved_ssl_write, saved_ssl_read, saved_go;
static int has_go, has_unbound, has_hs;
static struct ssl_pending saved_unbound;
static __u64 saved_hs;
static int has_ssl_write, has_ssl_read, has_ssl_sock, has_tls;
static __u64 ssl_sock, tls_key;
static __u8 tls_one = 1;
#endif

static void *bpf_map_lookup_elem(void *map, const void *key) {
    __u64 k = *(const __u64 *)key;
    if (map == &flows && has_flow && flow_key == k) return &saved_flow;
    if (map == &sends && has_send && send_key == k) return &saved_send;
    if (map == &receives && has_recv) return &saved_recv;
    if (map == &http_scratch) return &saved_http;
#ifndef ARTEMIS_HTTP_OFF
    if (map == &http_seqs && has_seq) return &saved_seq;
    if (map == &ssl_writes && has_ssl_write) return &saved_ssl_write;
    if (map == &ssl_reads && has_ssl_read) return &saved_ssl_read;
    if (map == &ssl_socks && has_ssl_sock) return &ssl_sock;
    if (map == &go_calls && has_go) return &saved_go;
    if (map == &ssl_unbound && has_unbound) return &saved_unbound;
    if (map == &ssl_handshakes && has_hs) return &saved_hs;
    if (map == &tls_socks && has_tls && tls_key == k) return &tls_one;
#endif
    return NULL;
}

static long bpf_map_update_elem(void *map, const void *key, const void *value, __u64 flags) {
    (void)flags;
    if (map == &flows) {
        flow_key = *(const __u64 *)key;
        memcpy(&saved_flow, value, sizeof(saved_flow));
        has_flow = 1;
    } else if (map == &closed_flows) {
        memcpy(&saved_closed, value, sizeof(saved_closed));
        saved_closed_count++;
    } else if (map == &sends) {
        send_key = *(const __u64 *)key;
        memcpy(&saved_send, value, sizeof(saved_send));
        has_send = 1;
    } else if (map == &receives) {
        memcpy(&saved_recv, value, sizeof(saved_recv)); has_recv = 1;
    }
#ifndef ARTEMIS_HTTP_OFF
    else if (map == &http_seqs && !(flags == BPF_NOEXIST && has_seq)) {
        memcpy(&saved_seq, value, sizeof(saved_seq)); has_seq = 1;
    }
    else if (map == &ssl_writes) { memcpy(&saved_ssl_write, value, sizeof(saved_ssl_write)); has_ssl_write = 1; }
    else if (map == &ssl_reads) { memcpy(&saved_ssl_read, value, sizeof(saved_ssl_read)); has_ssl_read = 1; }
    else if (map == &ssl_socks) { ssl_sock = *(const __u64 *)value; has_ssl_sock = 1; }
    else if (map == &go_calls) { memcpy(&saved_go, value, sizeof(saved_go)); has_go = 1; }
    else if (map == &ssl_unbound) { memcpy(&saved_unbound, value, sizeof(saved_unbound)); has_unbound = 1; }
    else if (map == &ssl_handshakes) { saved_hs = *(const __u64 *)value; has_hs = 1; }
    else if (map == &tls_socks) { tls_key = *(const __u64 *)key; has_tls = 1; }
#endif
    return 0;
}

static long bpf_map_delete_elem(void *map, const void *key) {
    (void)key;
    if (map == &sends) has_send = 0;
    if (map == &receives) has_recv = 0;
#ifndef ARTEMIS_HTTP_OFF
    if (map == &http_seqs) has_seq = 0;
    if (map == &ssl_writes) has_ssl_write = 0;
    if (map == &ssl_reads) has_ssl_read = 0;
    if (map == &go_calls) has_go = 0;
    if (map == &ssl_unbound) has_unbound = 0;
    if (map == &ssl_handshakes) has_hs = 0;
    if (map == &tls_socks && tls_key == *(const __u64 *)key) has_tls = 0;
#endif
    return 0;
}

static __u64 bpf_ktime_get_ns(void) { return now++; }
static __u64 current_tgid = 42;
static __u64 bpf_get_current_pid_tgid(void) { return (current_tgid << 32) | 43; }
static long bpf_probe_read(void *dst, __u32 size, const void *src) {
    if (!src) return -1;
    memcpy(dst, src, size);
    return 0;
}
static long bpf_perf_event_output(void *ctx, void *map, __u64 flags, void *data, __u64 size) {
    (void)ctx; (void)map; (void)flags; (void)data;
    assert(size >= 144 && size <= sizeof(struct http_event)); http_count++; return 0;
}

int main(void) {
    struct sock sk = {.__sk_common = {.skc_family = 2, .skc_num = 45000, .skc_dport = 0x5000}};
    struct pt_regs ctx = {.di = (unsigned long)&sk, .dx = 1000};
    on_sendmsg(&ctx);
    assert(!has_flow);
    ctx.ax = (unsigned long)-11;
    on_sendmsg_return(&ctx);
    assert(!has_flow && !has_send);
    // An int return lands zero-extended in rax: -EAGAIN is 0xfffffff5.
    on_sendmsg(&ctx);
    ctx.ax = 0xfffffff5UL;
    on_sendmsg_return(&ctx);
    assert(!has_flow && !has_send);
    on_sendmsg(&ctx);
    ctx.ax = 17;
    on_sendmsg_return(&ctx);
    assert(saved_flow.tx_bytes == 17 && !has_send);
    assert(saved_flow.role == ROLE_CLIENT);
    __u64 generation = saved_flow.opened_ns;
    struct set_state_args close = {.skaddr = &sk, .newstate = TCP_CLOSE};
    on_set_state(&close);
    assert(saved_flow.closed_ns != 0);
    on_sendmsg(&ctx);
    ctx.ax = 5;
    on_sendmsg_return(&ctx);
    assert(saved_flow.tx_bytes == 5 && saved_flow.opened_ns != generation && !saved_flow.closed_ns);
    // The socket's memory taken by another process's connection to another
    // peer, its close never seen: the old entry is not this socket, so the
    // send starts a new flow owned by the sender instead of adding to it.
    {
        __u64 old_generation = saved_flow.opened_ns;
        assert(saved_flow.tgid == 42);
        sk.__sk_common.skc_dport = 0x5100;
        sk.__sk_common.skc_daddr = 0x0a000001;
        current_tgid = 7;
        on_sendmsg(&ctx);
        ctx.ax = 9;
        on_sendmsg_return(&ctx);
        assert(saved_flow.tx_bytes == 9 && saved_flow.opened_ns != old_generation && saved_flow.tgid == 7);
        assert(saved_flow.rport == 0x0051);
        // The same connection again is the same flow.
        on_sendmsg(&ctx);
        ctx.ax = 3;
        on_sendmsg_return(&ctx);
        assert(saved_flow.tx_bytes == 12 && saved_flow.tgid == 7);
        current_tgid = 42;
        sk.__sk_common.skc_dport = 0x5000;
        sk.__sk_common.skc_daddr = 0;
        has_flow = 0;
        on_sendmsg(&ctx);
        ctx.ax = 5;
        on_sendmsg_return(&ctx);
    }

    // A connect that failed (SYN_SENT -> CLOSE) leaves a closed client flow
    // marked failed, with no owner; one that was established does not.
    {
        has_flow = 0;
        saved_closed_count = 0;
        struct sock fsk = {.__sk_common = {.skc_family = 2, .skc_num = 45001, .skc_dport = 0x5000}};
        flow_key = (__u64)&fsk;
        struct set_state_args refused = {.skaddr = &fsk, .oldstate = TCP_SYN_SENT, .newstate = TCP_CLOSE};
        on_set_state(&refused);
        assert(saved_closed_count == 1 && saved_closed.connect_failed == 1);
        assert(saved_closed.closed_ns != 0 && saved_closed.role == ROLE_CLIENT && saved_closed.tgid == 0);
        assert(saved_closed.tx_bytes == 0);
        saved_closed_count = 0;
        // An established connection closing is not a failure.
        has_flow = 0;
        struct set_state_args up = {.skaddr = &fsk, .oldstate = TCP_SYN_SENT, .newstate = TCP_ESTABLISHED};
        on_set_state(&up);
        struct set_state_args fin = {.skaddr = &fsk, .oldstate = 9, .newstate = TCP_CLOSE};
        on_set_state(&fin);
        assert(saved_closed_count == 1 && saved_closed.connect_failed == 0);
        has_flow = 0;
        flow_key = 0;
    }
    has_flow = 0;
    sk.__sk_common.skc_num = 80;
    sk.__sk_common.skc_dport = 0xc8af;
    ctx.si = 100;
    on_cleanup_rbuf(&ctx);
    assert(saved_flow.role == ROLE_SERVER && saved_flow.phase == 2);
    ctx.si = 0;
    on_sendmsg(&ctx);
    ctx.ax = 20;
    on_sendmsg_return(&ctx);
    assert(saved_flow.requests == 1 && saved_flow.latency_ns > 0);
#ifndef ARTEMIS_HTTP_OFF
    assert(!http_prefix((const __u8 *)"PRI * HTTP/2.0", 14));
    assert(!http_prefix((const __u8 *)"P\0\0\0", 4));
    assert(http_prefix((const __u8 *)"POST", 4));
    assert(http_prefix((const __u8 *)"HTTP/", 5));
    {
        int req = -1;
        const __u8 startup[16] = {0, 0, 0, 40, 0, 3, 0, 0, 'u', 's', 'e', 'r', 0, 'a', 0, 0};
        assert(infer(startup, 16, 40, &req) == PROTO_PGSQL && req == 1);
        const __u8 query[16] = {'Q', 0, 0, 0, 14, 'S', 'E', 'L', 'E', 'C', 'T', ' ', '1', 0};
        assert(infer(query, 16, 15, &req) == PROTO_PGSQL && req == 1);
        assert(infer(query, 16, 16, &req) == 0); // the length must match the call
        const __u8 ready[8] = {'Z', 0, 0, 0, 5, 'I'};
        assert(infer(ready, 8, 6, &req) == PROTO_PGSQL && req == 0);
        assert(infer((const __u8 *)"*2\r\n$3\r\nGET", 16, 22, &req) == PROTO_REDIS && req == 1);
        assert(infer((const __u8 *)"*12\r\n$3\r\nSET", 16, 40, &req) == PROTO_REDIS);
        const __u8 mysql[16] = {9, 0, 0, 0, 0x03, 'S', 'E', 'L', 'E', 'C', 'T', ' ', '1'};
        assert(infer(mysql, 16, 13, &req) == PROTO_MYSQL && req == 1);
        const __u8 kafka[16] = {0, 0, 0, 30, 0, 3, 0, 9, 0, 0, 0, 7, 0, 4, 'a', 'b'};
        assert(infer(kafka, 16, 34, &req) == PROTO_KAFKA && req == 1);
        assert(infer(kafka, 16, 35, &req) == 0);
        const __u8 amqp[16] = {'A', 'M', 'Q', 'P', 0, 0, 9, 1};
        assert(infer(amqp, 16, 8, &req) == PROTO_AMQP && req == 1);
        const __u8 publish[16] = {1, 0, 1, 0, 0, 0, 9, 0, 60, 0, 40, 0, 0, 1, 'x', 0};
        assert(infer(publish, 16, 17, &req) == PROTO_AMQP && req == -1);
        assert(infer(publish, 16, 18, &req) == 0);
        const __u8 noise[16] = {0x16, 3, 1, 2, 0, 1, 0, 1, 0xfc, 3, 3, 9, 9, 9, 9, 9};
        assert(infer(noise, 16, 517, &req) == 0); // a TLS ClientHello
        assert(infer((const __u8 *)"PRI * HTTP/2.0\r\n\r\nSM", 16, 24, &req) == PROTO_HTTP2 && req == 1);
        const __u8 settings[16] = {0, 0, 6, 4, 0, 0, 0, 0, 0, 0, 3, 0, 0, 0, 100};
        assert(infer(settings, 16, 15, &req) == PROTO_HTTP2 && req == -1);
        assert(infer(settings, 16, 14, &req) == 0);
        const __u8 window[16] = {0, 0, 4, 8, 0, 0, 0, 0, 0, 0, 0, 0x10, 0};
        assert(infer(window, 16, 13, &req) == PROTO_HTTP2);
        const __u8 ping[16] = {0, 0, 8, 6, 1, 0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7};
        assert(infer(ping, 16, 17, &req) == PROTO_HTTP2);
        const __u8 headers[16] = {0, 0, 3, 1, 4, 0, 0, 0, 5, 0x82, 0x86, 0x84};
        assert(infer(headers, 16, 12, &req) == PROTO_HTTP2 && req == -1);
        assert(infer(headers, 16, 40, &req) == 0);
    }
    struct iovec iov = {.iov_base = "GET / HTTP/1.1\r\n\r\n", .iov_len = 18};
    struct msghdr msg = {.msg_iter = {.iov = &iov, .nr_segs = 1}};
    ctx.si = (unsigned long)&msg; ctx.ax = 18; ctx.r8 = 0;
    on_recvmsg(&ctx); on_recvmsg_return(&ctx);
    assert(http_count == 1 && saved_http.captured == 18 && saved_http.direction == 0);
    assert(!memcmp(saved_http.data, iov.iov_base, 18));
    ctx.r8 = 2; on_recvmsg(&ctx); on_recvmsg_return(&ctx); assert(http_count == 1);
    // 5.19+: the fifth argument is the addr_len pointer, whose address bits
    // are not flags; the flags are the fourth.
    ctx.r8 = 0xffffc90000a3be2cUL; ctx.cx = 0; ctx.ax = 18;
    on_recvmsg(&ctx); on_recvmsg_return(&ctx);
    assert(http_count == 2 && saved_http.captured == 18 && saved_http.direction == 0);
    ctx.cx = 2; on_recvmsg(&ctx); on_recvmsg_return(&ctx); assert(http_count == 2);
    ctx.cx = 0;
    // Captured inside tcp_recvmsg at tcp_cleanup_rbuf; the kretprobe, when
    // the kernel runs it at all, finds nothing left to capture.
    on_recvmsg(&ctx);
    ctx.si = 18; on_cleanup_rbuf(&ctx); ctx.si = (unsigned long)&msg;
    assert(http_count == 3 && saved_http.captured == 18 && saved_http.direction == 0);
    on_recvmsg_return(&ctx); assert(http_count == 3);
    struct iovec split[2] = {{.iov_base = "HTTP/", .iov_len = 5}, {.iov_base = "1.1 204 No Content\r\n\r\n", .iov_len = 21}};
    msg.msg_iter.iov = split; msg.msg_iter.nr_segs = 2;
    ctx.r8 = 0; ctx.ax = 8;
    on_sendmsg(&ctx); on_sendmsg_return(&ctx);
    assert(http_count == 5 && saved_http.captured == 3 && saved_http.total == 3);
    assert(!memcmp(saved_http.data, "1.1", 3));
    // Event counters are the stream's own offsets, from its first capture:
    // nothing was sent after HTTP was recognised but these 8 bytes.
    assert(saved_http.flow.tx_bytes == 8 && saved_seq.tx == 8 && saved_seq.rx == 54);
#endif
    {
        // DNS over an unconnected UDP socket: the peer comes from msg_name.
        has_flow = 0; http_count = 0;
#ifndef ARTEMIS_HTTP_OFF
        has_seq = 0;
#endif
        struct sock udp = {.__sk_common = {.skc_family = 2, .skc_num = 40000}};
        __u8 to[24] = {2, 0, 0, 53, 10, 43, 0, 10};
        struct iovec q = {.iov_base = "\x12\x34\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00", .iov_len = 12};
        struct msghdr m = {.msg_name = to, .msg_iter = {.iov = &q, .nr_segs = 1}};
        struct pt_regs u = {.di = (unsigned long)&udp, .si = (unsigned long)&m, .ax = 12};
        on_udp_sendmsg(&u); on_udp_sendmsg_return(&u);
        assert(has_flow && flow_key >> 48 == 0 && flow_key != (__u64)&udp);
        assert(saved_flow.protocol == PROTO_DNS && saved_flow.role == ROLE_CLIENT);
        assert(saved_flow.rport == 53 && saved_flow.raddr[0] == 10 && saved_flow.raddr[3] == 10);
        assert(saved_flow.tx_bytes == 12);
#ifndef ARTEMIS_HTTP_OFF
        assert(http_count == 1 && saved_http.captured == 12 && saved_http.socket == flow_key);
#endif
        u.ax = 40; on_udp_recvmsg(&u); on_udp_recvmsg_return(&u);
        assert(saved_flow.rx_bytes == 40);
        // Other ports are not followed.
        has_flow = 0; to[3] = 54;
        on_udp_sendmsg(&u); on_udp_sendmsg_return(&u);
        assert(!has_flow);
    }
    {
        // CoreDNS on a dual-stack [::]:53 socket: the query arrives as
        // ::ffff:10.43.0.10 (sockaddr_in6), the answer leaves through
        // udp_sendmsg as a sockaddr_in. One flow takes both.
        has_flow = 0;
        struct sock dns = {.__sk_common = {.skc_family = 10, .skc_num = 53}};
        __u8 from6[24] = {10, 0, 0x9c, 0x40, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 10, 43, 0, 10};
        struct msghdr m6 = {.msg_name = from6};
        struct pt_regs r = {.di = (unsigned long)&dns, .si = (unsigned long)&m6, .cx = 0, .r8 = 0xffffc90000a3be2cUL, .ax = 30};
        on_udp_recvmsg(&r); on_udp_recvmsg_return(&r);
        assert(has_flow && saved_flow.role == ROLE_SERVER && saved_flow.family == 2 && saved_flow.rx_bytes == 30);
        assert(saved_flow.raddr[0] == 10 && saved_flow.raddr[3] == 10 && saved_flow.raddr[4] == 0 && saved_flow.rport == 40000);
        __u64 key = flow_key;
        __u8 to4[24] = {2, 0, 0x9c, 0x40, 10, 43, 0, 10};
        struct msghdr m4 = {.msg_name = to4};
        struct pt_regs s = {.di = (unsigned long)&dns, .si = (unsigned long)&m4, .ax = 90};
        on_udp_sendmsg(&s); on_udp_sendmsg_return(&s);
        assert(flow_key == key && saved_flow.tx_bytes == 90 && saved_flow.rx_bytes == 30);
    }
#ifndef ARTEMIS_HTTP_OFF
    {
        // HTTPS through OpenSSL: the ciphertext send is not captured, the
        // plaintext is, on the socket the SSL call wrote to; a read served
        // from OpenSSL's buffer (no tcp_recvmsg) finds the socket by its SSL.
        has_flow = 0; has_seq = 0;
        struct sock tls = {.__sk_common = {.skc_family = 2, .skc_num = 46000, .skc_dport = 0xbb01}};
        static char plain[] = "GET /x HTTP/1.1\r\nHost: a\r\n\r\n";
        static char cipher[] = {0x17, 0x03, 0x03, 0, 40};
        struct iovec cio = {cipher, sizeof(cipher)};
        struct msghdr cm = {.msg_iter = {.iov = &cio, .nr_segs = 1}};
        struct pt_regs w = {.di = 0x5551, .si = (unsigned long)plain, .dx = sizeof(plain) - 1};
        on_ssl_write(&w);
        struct pt_regs t = {.di = (unsigned long)&tls, .si = (unsigned long)&cm, .ax = sizeof(cipher)};
        unsigned before = http_count;
        on_sendmsg(&t); on_sendmsg_return(&t);
        assert(has_flow && has_tls && tls_key == (__u64)&tls && http_count == before);
        w.ax = sizeof(plain) - 1;
        on_ssl_write_return(&w);
        assert(http_count == before + 1 && saved_http.direction == 1 && saved_http.socket == (__u64)&tls);
        assert(!memcmp(saved_http.data, "GET /x", 6) && saved_flow.protocol == PROTO_HTTP && saved_flow.role == ROLE_CLIENT);
        static char reply[] = "HTTP/1.1 200 OK\r\n\r\n";
        __u64 got = sizeof(reply) - 1;
        struct pt_regs r = {.di = 0x5551, .si = (unsigned long)reply, .cx = (unsigned long)&got};
        on_ssl_read_ex(&r);
        r.ax = 1;
        on_ssl_read_ex_return(&r);
        assert(http_count == before + 2 && saved_http.direction == 0 && saved_http.total == got && !memcmp(saved_http.data, "HTTP/1.1 200", 12));
        // A failed SSL_read (WANT_READ) emits nothing.
        on_ssl_read(&r); r.ax = (unsigned long)-1; on_ssl_read_return(&r);
        assert(http_count == before + 2 && !has_ssl_read);

        // Go's crypto/tls: a new client socket; Write learns it through the
        // tcp_sendmsg on the way, a Read served from Go's buffer finds it by
        // the Conn. Returns come through the goroutine (r14).
        has_flow = 0; has_seq = 0; has_tls = 0; has_ssl_sock = 0;
        struct sock gs = {.__sk_common = {.skc_family = 2, .skc_num = 47000, .skc_dport = 0xbb01}};
        struct pt_regs gw = {.ax = 0xc000123000UL, .bx = (unsigned long)plain, .cx = sizeof(plain) - 1, .r14 = 0xc000004000UL};
        on_go_tls_write(&gw);
        assert(has_go && has_ssl_write && saved_ssl_write.go);
        struct pt_regs gt = {.di = (unsigned long)&gs, .si = (unsigned long)&cm, .ax = sizeof(cipher)};
        before = http_count;
        on_sendmsg(&gt); on_sendmsg_return(&gt);
        assert(!has_ssl_write && has_tls && tls_key == (__u64)&gs && ssl_sock == (__u64)&gs && http_count == before);
        gw.ax = sizeof(plain) - 1;
        on_go_tls_write_return(&gw);
        assert(!has_go && http_count == before + 1 && saved_http.socket == (__u64)&gs && !memcmp(saved_http.data, "GET /x", 6));
        struct pt_regs gr = {.ax = 0xc000123000UL, .bx = (unsigned long)reply, .cx = 512, .r14 = 0xc000004000UL};
        on_go_tls_read(&gr);
        gr.ax = sizeof(reply) - 1;
        on_go_tls_read_return(&gr);
        assert(!has_ssl_read && http_count == before + 2 && saved_http.direction == 0 && !memcmp(saved_http.data, "HTTP/1.1 200", 12));

        // Node.js: OpenSSL on memory buffers. The handshake makes no tcp_*
        // call; libuv's send right after binds the SSL object, and the
        // later SSL_write (again no tcp_* call) is captured on that socket.
        has_flow = 0; has_seq = 0; has_tls = 0; has_ssl_sock = 0;
        struct sock ns = {.__sk_common = {.skc_family = 2, .skc_num = 48000, .skc_dport = 0xbb01}};
        struct pt_regs h = {.di = 0x7771};
        on_ssl_handshake(&h); h.ax = (unsigned long)-1; on_ssl_handshake_return(&h);
        assert(has_unbound && saved_unbound.ssl == 0x7771);
        struct pt_regs nt = {.di = (unsigned long)&ns, .si = (unsigned long)&cm, .ax = sizeof(cipher)};
        before = http_count;
        on_sendmsg(&nt); on_sendmsg_return(&nt);
        assert(!has_unbound && has_tls && tls_key == (__u64)&ns && ssl_sock == (__u64)&ns && http_count == before);
        struct pt_regs nw = {.di = 0x7771, .si = (unsigned long)plain, .dx = sizeof(plain) - 1};
        on_ssl_write(&nw); nw.ax = sizeof(plain) - 1; on_ssl_write_return(&nw);
        assert(!has_unbound && http_count == before + 1 && saved_http.socket == (__u64)&ns && !memcmp(saved_http.data, "GET /x", 6));

        // Another process (a host daemon) whose SSL object finds this socket
        // (the same user-space address in another process) captures nothing:
        // the socket's flow belongs to process 42.
        assert(saved_flow.tgid == 42);
        current_tgid = 7;
        before = http_count;
        on_ssl_write(&nw); nw.ax = sizeof(plain) - 1; on_ssl_write_return(&nw);
        assert(http_count == before);
        current_tgid = 42;

        // Two TLS connections on one event loop: an SSL_write that knows no
        // socket binds only to a send the size of its records, not to the
        // other connection's send that happens to come next.
        has_tls = 0; has_ssl_sock = 0; has_unbound = 0;
        struct sock other = {.__sk_common = {.skc_family = 2, .skc_num = 48001, .skc_dport = 0xbb01}};
        struct sock mine = {.__sk_common = {.skc_family = 2, .skc_num = 48002, .skc_dport = 0xbb01}};
        struct pt_regs w2 = {.di = 0x8881, .si = (unsigned long)plain, .dx = sizeof(plain) - 1};
        on_ssl_write(&w2); w2.ax = sizeof(plain) - 1; on_ssl_write_return(&w2);
        assert(has_unbound && saved_unbound.ssl == 0x8881 && saved_unbound.len == sizeof(plain) - 1);
        struct pt_regs wrong = {.di = (unsigned long)&other, .si = (unsigned long)&cm, .dx = 4000, .ax = sizeof(cipher)};
        on_sendmsg(&wrong); on_sendmsg_return(&wrong);
        assert(!has_unbound && !(has_ssl_sock && ssl_sock == (__u64)&other));
        on_ssl_write(&w2); w2.ax = sizeof(plain) - 1; on_ssl_write_return(&w2);
        struct pt_regs right = {.di = (unsigned long)&mine, .si = (unsigned long)&cm, .dx = sizeof(plain) - 1 + 29, .ax = sizeof(cipher)};
        on_sendmsg(&right); on_sendmsg_return(&right);
        assert(!has_unbound && has_ssl_sock && ssl_sock == (__u64)&mine);
    }
#endif
    puts("flow accounting: failed/partial sends, socket reuse, existing server PASS");
}
