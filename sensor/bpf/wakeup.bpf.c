// Wakeup link for the Artemis Sensor (phase 16.5): which thread a TCP read woke.
//
// A client that hands its calls to an I/O thread (Lettuce, gRPC-Java, netty's
// WebClient) sends and reads on that thread, so the client span names the I/O
// thread, not the request's. Once the I/O thread has read the response it
// completes a future, and the waiting request thread is woken from it. That
// wakeup names the caller.
//
// - kprobe tcp_cleanup_rbuf (copied > 0): this thread just read; remember when.
//   flows.bpf.c captures receives on the same hook, so its event and this
//   mark carry nearly the same time.
// - raw_tracepoint sched_waking: a thread that read within WAKE_WINDOW_NS
//   wakes another thread of its own process. Reported, at most MAX_WAKES per
//   read; the agent links only a read that woke exactly one thread.
//
// A separate object so flows.bpf.c's verifier budget is untouched.
// Kernels: tcp_cleanup_rbuf and raw tracepoints exist from 4.17 on.
//
// Build: bpf/build.sh

typedef unsigned char __u8;
typedef unsigned int __u32;
typedef int __s32;
typedef unsigned long long __u64;

#define SEC(name) __attribute__((section(name), used))

static void *(*bpf_map_lookup_elem)(void *map, const void *key) = (void *)1;
static long (*bpf_map_update_elem)(void *map, const void *key, const void *value, __u64 flags) = (void *)2;
static long (*bpf_map_delete_elem)(void *map, const void *key) = (void *)3;
static long (*bpf_probe_read)(void *dst, __u32 size, const void *src) = (void *)4;
static __u64 (*bpf_ktime_get_ns)(void) = (void *)5;
static __u64 (*bpf_get_current_pid_tgid)(void) = (void *)14;
static long (*bpf_perf_event_output)(void *ctx, void *map, __u64 flags, void *data, __u64 size) = (void *)25;

#define BPF_MAP_TYPE_PERF_EVENT_ARRAY 4
#define BPF_MAP_TYPE_LRU_HASH 9
#define BPF_F_CURRENT_CPU 0xffffffffULL
#define BPF_ANY 0

// A wake this long after the read still counts: the I/O thread decodes the
// response and completes the future first.
#define WAKE_WINDOW_NS 2000000ULL
// More wakes than this from one read are ambiguous anyway.
#define MAX_WAKES 4

struct bpf_map_def {
    unsigned int type;
    unsigned int key_size;
    unsigned int value_size;
    unsigned int max_entries;
    unsigned int map_flags;
};

// x86_64 struct pt_regs.
struct pt_regs {
    unsigned long r15, r14, r13, r12, bp, bx, r11, r10, r9, r8, ax, cx, dx, si, di, orig_ax, ip, cs, flags, sp, ss;
};

struct bpf_raw_tracepoint_args {
    __u64 args[0];
};

// Only the fields read; CO-RE relocates them by name.
struct task_struct {
    __s32 pid;
    __s32 tgid;
} __attribute__((preserve_access_index));

struct read_mark {
    __u64 at_ns;
    __u32 wakes;
    __u32 pad;
};

struct wake_event {
    __u64 read_ns;
    __u64 wake_ns;
    __u32 tgid;
    __u32 waker;
    __u32 wakee;
    __u32 pad;
};

_Static_assert(sizeof(struct wake_event) == 32, "wake_event must match wakeup.rs");

// Last read per thread (pid_tgid). LRU: a thread that exits leaves no entry
// behind for long.
struct bpf_map_def SEC("maps") wake_reads = {
    .type = BPF_MAP_TYPE_LRU_HASH, .key_size = sizeof(__u64),
    .value_size = sizeof(struct read_mark), .max_entries = 16384,
};

struct bpf_map_def SEC("maps") wake_events = {
    .type = BPF_MAP_TYPE_PERF_EVENT_ARRAY, .key_size = sizeof(__u32),
    .value_size = sizeof(__u32), .max_entries = 0,
};

// void tcp_cleanup_rbuf(struct sock *sk, int copied)
SEC("kprobe/tcp_cleanup_rbuf")
int on_wake_read(struct pt_regs *ctx) {
    if ((int)ctx->si <= 0) return 0;
    __u64 id = bpf_get_current_pid_tgid();
    struct read_mark m = {.at_ns = bpf_ktime_get_ns()};
    bpf_map_update_elem(&wake_reads, &id, &m, BPF_ANY);
    return 0;
}

// TP_PROTO(struct task_struct *p)
SEC("raw_tracepoint/sched_waking")
int on_waking(struct bpf_raw_tracepoint_args *ctx) {
    __u64 id = bpf_get_current_pid_tgid();
    struct read_mark *m = bpf_map_lookup_elem(&wake_reads, &id);
    if (!m) return 0;
    __u64 now = bpf_ktime_get_ns();
    if (now - m->at_ns > WAKE_WINDOW_NS) {
        bpf_map_delete_elem(&wake_reads, &id);
        return 0;
    }
    struct task_struct *p = (struct task_struct *)ctx->args[0];
    __s32 pid = 0, tgid = 0;
    bpf_probe_read(&pid, sizeof(pid), &p->pid);
    bpf_probe_read(&tgid, sizeof(tgid), &p->tgid);
    if (tgid <= 0 || (__u32)tgid != (__u32)(id >> 32) || (__u32)pid == (__u32)id) return 0;
    if (m->wakes >= MAX_WAKES) return 0;
    m->wakes++;
    struct wake_event e = {
        .read_ns = m->at_ns, .wake_ns = now, .tgid = (__u32)tgid,
        .waker = (__u32)id, .wakee = (__u32)pid,
    };
    bpf_perf_event_output(ctx, &wake_events, BPF_F_CURRENT_CPU, &e, sizeof(e));
    return 0;
}

char LICENSE[] SEC("license") = "GPL";
