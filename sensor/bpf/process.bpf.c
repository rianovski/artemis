// Process lifecycle for the Artemis Sensor (phase 7): the exec, fork and exit
// events today's Tetragon reports, sent to the agent through a perf buffer.
// The agent keeps the process table (binary and pod per process) itself.
//
// Hooks that exist unchanged from kernel 4.18 (RHEL 8) to 5.15:
// - tracepoint sched/sched_process_exec: the binary as execve was given it
//   (`bprm->filename`, Tetragon's `binary`), read from the tracepoint's
//   data_loc field at its stable offset;
// - kprobe wake_up_new_task: a new process (not a thread), so the agent can
//   give it its parent's binary and pod as Tetragon's process cache does;
// - tracepoint sched/sched_process_exit: the thread group leader's exit.
//
// Build: bpf/build.sh

typedef unsigned char __u8;
typedef unsigned short __u16;
typedef unsigned int __u32;
typedef int __s32;
typedef unsigned long long __u64;

#define SEC(name) __attribute__((section(name), used))
#define __always_inline inline __attribute__((always_inline))

static void *(*bpf_map_lookup_elem)(void *map, const void *key) = (void *)1;
static long (*bpf_probe_read)(void *dst, __u32 size, const void *src) = (void *)4;
static __u64 (*bpf_ktime_get_ns)(void) = (void *)5;
static __u64 (*bpf_get_current_pid_tgid)(void) = (void *)14;
static long (*bpf_perf_event_output)(void *ctx, void *map, __u64 flags, void *data, __u64 size) = (void *)25;
static long (*bpf_probe_read_str)(void *dst, __u32 size, const void *src) = (void *)45;

#define BPF_MAP_TYPE_ARRAY 2
#define BPF_MAP_TYPE_PERCPU_ARRAY 6
#define BPF_MAP_TYPE_PERF_EVENT_ARRAY 4
#define BPF_F_CURRENT_CPU 0xffffffffULL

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

// Only the fields read; CO-RE relocates them by name.
struct task_struct {
    __s32 pid;
    __s32 tgid;
} __attribute__((preserve_access_index));

#define KIND_EXEC 1
#define KIND_FORK 2
#define KIND_EXIT 3
#define PATH_MAX_READ 256

struct event {
    __u64 ktime_ns;
    __u32 kind;
    __u32 tgid;
    __u32 parent_tgid;
    __u32 path_len;
    char path[PATH_MAX_READ];
};

_Static_assert(sizeof(struct event) == 24 + PATH_MAX_READ, "event must match Rust RawEvent");

struct bpf_map_def SEC("maps") process_events = {
    .type = BPF_MAP_TYPE_PERF_EVENT_ARRAY, .key_size = sizeof(__u32),
    .value_size = sizeof(__u32), .max_entries = 0,
};

// [0]: offset of sched_process_exec's `filename` data_loc field, from the
// tracepoint's format file (8 on most kernels, 12 on RHEL 9's).
struct bpf_map_def SEC("maps") process_config = {
    .type = BPF_MAP_TYPE_ARRAY, .key_size = sizeof(__u32),
    .value_size = sizeof(__u32), .max_entries = 1,
};

// The exec record is too large for the 512-byte BPF stack with room to spare.
struct bpf_map_def SEC("maps") process_scratch = {
    .type = BPF_MAP_TYPE_PERCPU_ARRAY, .key_size = sizeof(__u32),
    .value_size = sizeof(struct event), .max_entries = 1,
};

// sched_process_exec: common fields, then `__data_loc char[] filename`
// (offset in the low 16 bits), pid, old_pid.
SEC("tracepoint/sched/sched_process_exec")
int on_exec(void *ctx) {
    __u32 zero = 0;
    struct event *e = bpf_map_lookup_elem(&process_scratch, &zero);
    if (!e) return 0;
    __u32 *field = bpf_map_lookup_elem(&process_config, &zero);
    __u32 at = field && *field ? *field : 8;
    __u32 loc = 0;
    bpf_probe_read(&loc, sizeof(loc), (char *)ctx + (at & 0xff));
    e->ktime_ns = bpf_ktime_get_ns();
    e->kind = KIND_EXEC;
    e->tgid = bpf_get_current_pid_tgid() >> 32;
    e->parent_tgid = 0;
    long n = bpf_probe_read_str(e->path, PATH_MAX_READ, (char *)ctx + (loc & 0xFFFF));
    e->path_len = n > 0 ? (__u32)n - 1 : 0;
    __u64 size = 24 + (n > 0 ? (__u64)n : 0);
    if (size > sizeof(*e)) size = sizeof(*e);
    bpf_perf_event_output(ctx, &process_events, BPF_F_CURRENT_CPU, e, size & 0x1ff);
    return 0;
}

// void wake_up_new_task(struct task_struct *p)
SEC("kprobe/wake_up_new_task")
int on_new_task(struct pt_regs *ctx) {
    struct task_struct *p = (struct task_struct *)ctx->di;
    __s32 pid = 0, tgid = 0;
    bpf_probe_read(&pid, sizeof(pid), &p->pid);
    bpf_probe_read(&tgid, sizeof(tgid), &p->tgid);
    if (pid != tgid || tgid <= 0) return 0; // a thread
    struct event e = {};
    e.ktime_ns = bpf_ktime_get_ns();
    e.kind = KIND_FORK;
    e.tgid = (__u32)tgid;
    e.parent_tgid = bpf_get_current_pid_tgid() >> 32;
    bpf_perf_event_output(ctx, &process_events, BPF_F_CURRENT_CPU, &e, 24);
    return 0;
}

SEC("tracepoint/sched/sched_process_exit")
int on_exit(void *ctx) {
    __u64 id = bpf_get_current_pid_tgid();
    if ((__u32)id != (__u32)(id >> 32)) return 0; // a thread, not the process
    struct event e = {};
    e.ktime_ns = bpf_ktime_get_ns();
    e.kind = KIND_EXIT;
    e.tgid = id >> 32;
    bpf_perf_event_output(ctx, &process_events, BPF_F_CURRENT_CPU, &e, 24);
    return 0;
}

char LICENSE[] SEC("license") = "GPL";
