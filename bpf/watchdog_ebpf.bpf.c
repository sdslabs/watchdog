// SPDX-License-Identifier: MIT OR GPL-2.0
#include "vmlinux.h"
#include <bpf/bpf_helpers.h>
#include <bpf/bpf_core_read.h>
#include <bpf/bpf_tracing.h>

char LICENSE[] SEC("license") = "GPL";

#define MAX_FILENAME_LEN 128
#define MAX_ARG_LEN      128
#define MAX_ARGS         12
#define TASK_COMM_LEN    16

#define EVENT_EXEC 1
#define EVENT_EXIT 2

struct session_info {
    __u32 root_pid;
    __u32 auid;
    __u32 uid;
    __u8  is_priv_entry;
    __u8  spawned_child;
    __u16 _pad;
};

struct watchdog_event {
    __u64 timestamp_ns;
    __u32 event_type;
    __u32 pid;
    __u32 ppid;
    __u32 root_pid;
    __u32 uid;
    __u32 euid;
    __u32 auid;
    __s32 exit_code;
    __u8  is_sudo_or_su;
    __u8  in_session;
    __u8  spawned_child;
    __u8  argc;
    char  comm[TASK_COMM_LEN];
    char  filename[MAX_FILENAME_LEN];
    char  args[MAX_ARGS][MAX_ARG_LEN];
};

struct {
    __uint(type, BPF_MAP_TYPE_RINGBUF);
    __uint(max_entries, 2 * 1024 * 1024);
} events SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_HASH);
    __uint(max_entries, 8192);
    __type(key, __u32);
    __type(value, struct session_info);
} tracked_sessions SEC(".maps");

#define FNAME_PAD        32
#define TAIL_LEN         9
#define HELPER_TAIL_LEN  13

static __always_inline bool match_tail_len(const char *tail, int tail_len, const char *lit, int len)
{
    int sep_idx = tail_len - len - 1;
    char sep = tail[sep_idx];
    if (sep != '\0' && sep != '/')
        return false;

    #pragma unroll
    for (int i = 0; i < len; i++) {
        if (tail[tail_len - len + i] != lit[i])
            return false;
    }
    return true;
}

static __always_inline bool is_priv_binary(const char *fname_buf, __u32 end_idx)
{
    
    if (end_idx < FNAME_PAD + 1 || end_idx >= FNAME_PAD + MAX_FILENAME_LEN)
        return false;

    __u32 start = (end_idx - TAIL_LEN) & 0xff;
    char tail[TAIL_LEN] = {};
    if (bpf_probe_read_kernel(tail, sizeof(tail), fname_buf + start) != 0)
        return false;

    if (match_tail_len(tail, TAIL_LEN, "sudo", 4))     return true;
    if (match_tail_len(tail, TAIL_LEN, "sudo.ws", 7))  return true;
    if (match_tail_len(tail, TAIL_LEN, "sudo-rs", 7))  return true;
    if (match_tail_len(tail, TAIL_LEN, "sudoedit", 8)) return true;
    if (match_tail_len(tail, TAIL_LEN, "su", 2))       return true;
    if (match_tail_len(tail, TAIL_LEN, "doas", 4))     return true;
    if (match_tail_len(tail, TAIL_LEN, "pkexec", 6))   return true;

    return false;
}

static __always_inline bool is_arg_eq(const char *const *argv_ptr, int idx, const char *lit, int len_with_nul)
{
    if (!argv_ptr)
        return false;

    const char *arg = NULL;
    if (bpf_probe_read_user(&arg, sizeof(arg), &argv_ptr[idx]) < 0 || !arg)
        return false;

    char buf[8] = {};
    if (len_with_nul > (int)sizeof(buf))
        return false;

    if (bpf_probe_read_user_str(buf, sizeof(buf), arg) != len_with_nul)
        return false;

    #pragma unroll
    for (int i = 0; i < len_with_nul; i++) {
        if (buf[i] != lit[i])
            return false;
    }
    return true;
}

static __always_inline bool is_ignored_helper(
    const char *fname_buf,
    __u32 end_idx,
    const char *const *argv_ptr
)
{
    if (end_idx < FNAME_PAD + 1 || end_idx >= FNAME_PAD + MAX_FILENAME_LEN)
        return false;

    __u32 start = (end_idx - HELPER_TAIL_LEN) & 0xff;
    char htail[HELPER_TAIL_LEN] = {};
    if (bpf_probe_read_kernel(htail, sizeof(htail), fname_buf + start) != 0)
        return false;

    if (match_tail_len(htail, HELPER_TAIL_LEN, "unix_chkpwd", 11))  return true;
    if (match_tail_len(htail, HELPER_TAIL_LEN, "unix2_chkpwd", 12)) return true;

    if (match_tail_len(htail, HELPER_TAIL_LEN, "watchdog", 8))
        return is_arg_eq(argv_ptr, 1, "drain", 6);

    return false;
}

static __always_inline int trace_exec(const char *filename_ptr, const char *const *argv_ptr)
{
    char fname_buf[FNAME_PAD + MAX_FILENAME_LEN] = {};
    char *fname = fname_buf + FNAME_PAD;

    long n = bpf_probe_read_user_str(fname, MAX_FILENAME_LEN, filename_ptr);
    if (n <= 1 || n > MAX_FILENAME_LEN)
        return 0;

    __u32 end_idx = FNAME_PAD + (__u32)(n - 1);

    __u64 id = bpf_get_current_pid_tgid();
    __u32 pid = (__u32)(id >> 32);

    struct task_struct *task = (struct task_struct *)bpf_get_current_task();
    __u32 ppid = BPF_CORE_READ(task, real_parent, tgid);
    __u32 uid = (__u32)bpf_get_current_uid_gid();
    __u32 euid = BPF_CORE_READ(task, cred, euid.val);
    __u32 auid = BPF_CORE_READ(task, loginuid.val);

    bool priv_bin = is_priv_binary(fname_buf, end_idx);
    __u8 in_session = 0;

    struct session_info *self_sess = bpf_map_lookup_elem(&tracked_sessions, &pid);
    if (self_sess)
        in_session = 1;

    struct session_info *parent_sess = NULL;
    if (!self_sess) {
        parent_sess = bpf_map_lookup_elem(&tracked_sessions, &ppid);
        if (parent_sess)
            in_session = 1;
    }

    if (!priv_bin && !in_session)
        return 0;

    if (!priv_bin && is_ignored_helper(fname_buf, end_idx, argv_ptr))
        return 0;

    __u32 root_pid = 0;

    if (priv_bin) {
        struct session_info new_sess = {
            .root_pid = pid,
            .auid = auid,
            .uid = uid,
            .is_priv_entry = 1,
            .spawned_child = 0,
        };
        bpf_map_update_elem(&tracked_sessions, &pid, &new_sess, BPF_ANY);
        root_pid = pid;
    } else if (self_sess) {
        root_pid = self_sess->root_pid;
    } else if (parent_sess) {
        root_pid = parent_sess->root_pid;

        struct session_info child_sess = {
            .root_pid = parent_sess->root_pid,
            .auid = parent_sess->auid,
            .uid = uid,
            .is_priv_entry = 0,
            .spawned_child = 0,
        };
        bpf_map_update_elem(&tracked_sessions, &pid, &child_sess, BPF_ANY);
    }

    if (!priv_bin && root_pid != 0 && root_pid != pid) {
        struct session_info *root_sess = bpf_map_lookup_elem(&tracked_sessions, &root_pid);
        if (root_sess)
            root_sess->spawned_child = 1;
    }

    struct watchdog_event *evt = bpf_ringbuf_reserve(&events, sizeof(*evt), 0);
    if (!evt)
        return 0;

    evt->timestamp_ns = bpf_ktime_get_ns();
    evt->event_type = EVENT_EXEC;
    evt->pid = pid;
    evt->ppid = ppid;
    evt->root_pid = root_pid;
    evt->uid = uid;
    evt->euid = euid;
    evt->auid = auid;
    evt->exit_code = 0;
    evt->is_sudo_or_su = priv_bin ? 1 : 0;
    evt->in_session = in_session;
    evt->spawned_child = 0;
    evt->argc = 0;

    bpf_get_current_comm(evt->comm, sizeof(evt->comm));
    __builtin_memcpy(evt->filename, fname, MAX_FILENAME_LEN);

    if (argv_ptr) {
        #pragma unroll
        for (int i = 0; i < MAX_ARGS; i++) {
            const char *argp = NULL;
            if (bpf_probe_read_user(&argp, sizeof(argp), &argv_ptr[i]) < 0 || !argp)
                break;
            long n = bpf_probe_read_user_str(evt->args[i], MAX_ARG_LEN, argp);
            if (n <= 0)
                break;
            evt->argc++;
        }
    }

    bpf_ringbuf_submit(evt, 0);
    return 0;
}

SEC("tp/syscalls/sys_enter_execve")
int handle_execve(struct trace_event_raw_sys_enter *ctx)
{
    const char *filename = (const char *)ctx->args[0];
    const char *const *argv = (const char *const *)ctx->args[1];
    return trace_exec(filename, argv);
}

SEC("tp/syscalls/sys_enter_execveat")
int handle_execveat(struct trace_event_raw_sys_enter *ctx)
{
    const char *filename = (const char *)ctx->args[1];
    const char *const *argv = (const char *const *)ctx->args[2];
    return trace_exec(filename, argv);
}

SEC("tp/sched/sched_process_fork")
int handle_fork(struct trace_event_raw_sched_process_fork *ctx)
{
    __u32 parent_pid = (__u32)ctx->parent_pid;
    __u32 child_pid = (__u32)ctx->child_pid;

    struct session_info *parent_sess = bpf_map_lookup_elem(&tracked_sessions, &parent_pid);
    if (!parent_sess)
        return 0;

    struct session_info child_sess = {
        .root_pid = parent_sess->root_pid,
        .auid = parent_sess->auid,
        .uid = parent_sess->uid,
        .is_priv_entry = 0,
        .spawned_child = 0,
    };
    bpf_map_update_elem(&tracked_sessions, &child_pid, &child_sess, BPF_ANY);
    return 0;
}

SEC("tp/sched/sched_process_exit")
int handle_exit(void *ctx)
{
    __u64 id = bpf_get_current_pid_tgid();
    __u32 tgid = (__u32)(id >> 32);
    __u32 tid = (__u32)id;

    if (tgid != tid)
        return 0;

    struct session_info *sess = bpf_map_lookup_elem(&tracked_sessions, &tgid);
    if (!sess)
        return 0;

    if (sess->is_priv_entry == 1) {
        struct task_struct *task = (struct task_struct *)bpf_get_current_task();
        __s32 raw_exit = BPF_CORE_READ(task, exit_code);

        struct watchdog_event *evt = bpf_ringbuf_reserve(&events, sizeof(*evt), 0);
        if (evt) {
            evt->timestamp_ns = bpf_ktime_get_ns();
            evt->event_type = EVENT_EXIT;
            evt->pid = tgid;
            evt->ppid = BPF_CORE_READ(task, real_parent, tgid);
            evt->root_pid = sess->root_pid;
            evt->uid = sess->uid;
            evt->euid = BPF_CORE_READ(task, cred, euid.val);
            evt->auid = sess->auid;
            evt->exit_code = (raw_exit >> 8) & 0xff;
            evt->is_sudo_or_su = 1;
            evt->in_session = 1;
            evt->spawned_child = sess->spawned_child;
            evt->argc = 0;
            evt->filename[0] = '\0';
            bpf_get_current_comm(evt->comm, sizeof(evt->comm));
            bpf_ringbuf_submit(evt, 0);
        }
    }

    bpf_map_delete_elem(&tracked_sessions, &tgid);
    return 0;
}
