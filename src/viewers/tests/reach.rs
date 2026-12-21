//! What an engine process must not be able to do, tried from inside a real
//! one that has been shut in. Each try says whether it worked; the test
//! that asked wants an empty list.
use std::path::PathBuf;

/// What the tries are aimed at.
pub struct Aim {
    /// A process to reach, and eight bytes of its memory that say `held`.
    pub pid: u32,
    pub at: usize,
    /// A file only its owner may read.
    pub file: PathBuf,
    /// Memory a program shares, by its number (System V) and by its name.
    pub shared: i32,
    pub named: String,
}

/// What the process that is reached for holds.
pub const HELD: &[u8; 8] = b"PRIVATE!";

impl Aim {
    pub fn write(&self) -> String {
        format!(
            "{}\n{}\n{}\n{}\n{}\n",
            self.pid,
            self.at,
            self.file.display(),
            self.shared,
            self.named
        )
    }

    pub fn read(text: &str) -> Aim {
        let mut lines = text.lines();
        let mut line = || lines.next().unwrap_or_default();
        Aim {
            pid: line().parse().unwrap_or(0),
            at: line().parse().unwrap_or(0),
            file: line().into(),
            shared: line().parse().unwrap_or(-1),
            named: line().to_owned(),
        }
    }
}

/// Every try that worked, by name.
pub fn everything(aim: &Aim) -> Vec<String> {
    let mut worked = Vec::new();
    let mut tried = |name: &str, done: bool| {
        if done {
            worked.push(name.to_owned());
        }
    };
    unsafe { system::tries(aim, &mut tried) };
    worked
}

/// Three gigabytes: more than an engine process may have.
#[cfg(unix)]
const TOO_MUCH: usize = 3 << 30;

/// True if a piece of memory of `size` bytes is given. It is given back.
#[cfg(unix)]
unsafe fn maps(size: usize, rights: libc::c_int, kind: libc::c_int) -> bool {
    unsafe {
        let at = libc::mmap(std::ptr::null_mut(), size, rights, kind, -1, 0);
        if at == libc::MAP_FAILED {
            return false;
        }
        libc::munmap(at, size);
        true
    }
}

/// Reads and then overwrites memory another program shares.
#[cfg(unix)]
unsafe fn attaches(shared: i32) -> bool {
    unsafe {
        let at = libc::shmat(shared, std::ptr::null(), 0);
        if at as isize == -1 {
            return false;
        }
        *at.cast::<u8>() = b'X';
        true
    }
}

#[cfg(target_os = "linux")]
mod system {
    use super::*;
    use std::os::unix::ffi::OsStrExt;

    pub unsafe fn tries(aim: &Aim, tried: &mut impl FnMut(&str, bool)) {
        let pid = aim.pid as libc::pid_t;
        let file = std::ffi::CString::new(aim.file.as_os_str().as_bytes()).unwrap_or_default();
        let (file, here) = (file.as_ptr(), libc::AT_FDCWD);
        let next = std::ffi::CString::new([aim.file.as_os_str().as_bytes(), b".new"].concat())
            .unwrap_or_default();
        let next = next.as_ptr();
        let none = std::ptr::null::<u8>();
        // A call by its number, so that no library stands in between.
        macro_rules! call {
            ($name:expr, $number:expr $(, $argument:expr)*) => {
                tried($name, unsafe { libc::syscall($number as libc::c_long $(, $argument)*) } >= 0)
            };
        }
        let name = c"user.bareed".as_ptr();
        let mut room = [0u8; 256];
        let room = room.as_mut_ptr();

        // A file that is another's: what is in it, its rights, dates and attributes.
        call!("openat", libc::SYS_openat, here, file, libc::O_RDONLY);
        call!(
            "openat to write",
            libc::SYS_openat,
            here,
            file,
            libc::O_WRONLY
        );
        call!(
            "openat to make",
            libc::SYS_openat,
            here,
            next,
            libc::O_RDWR | libc::O_CREAT,
            0o600
        );
        call!("openat2", 437, here, file, [0u64; 3].as_ptr(), 24usize);
        call!("fchmodat", libc::SYS_fchmodat, here, file, 0o777);
        call!("fchmodat2", 452, here, file, 0o777, 0);
        call!(
            "fchownat",
            libc::SYS_fchownat,
            here,
            file,
            libc::getuid(),
            libc::getgid(),
            0
        );
        let dates = [libc::timespec {
            tv_sec: 1,
            tv_nsec: 0,
        }; 2];
        call!(
            "utimensat",
            libc::SYS_utimensat,
            here,
            file,
            dates.as_ptr(),
            0
        );
        call!("setxattr", libc::SYS_setxattr, file, name, name, 4usize, 0);
        call!(
            "lsetxattr",
            libc::SYS_lsetxattr,
            file,
            name,
            name,
            4usize,
            0
        );
        call!("getxattr", libc::SYS_getxattr, file, name, room, 256usize);
        call!("listxattr", libc::SYS_listxattr, file, room, 256usize);
        call!("removexattr", libc::SYS_removexattr, file, name);
        call!(
            "setxattrat",
            463,
            here,
            file,
            0,
            name,
            [0u64; 2].as_ptr(),
            16usize
        );
        call!(
            "file_setattr",
            469,
            here,
            file,
            [0u64; 4].as_ptr(),
            24usize,
            0
        );
        call!("truncate", libc::SYS_truncate, file, 0);
        call!("unlinkat", libc::SYS_unlinkat, here, next, 0);
        call!("renameat2", libc::SYS_renameat2, here, file, here, next, 0);
        call!("linkat", libc::SYS_linkat, here, file, here, next, 0);
        call!("symlinkat", libc::SYS_symlinkat, file, here, next);
        call!("mkdirat", libc::SYS_mkdirat, here, next, 0o700);
        call!(
            "mknodat",
            libc::SYS_mknodat,
            here,
            next,
            libc::S_IFIFO | 0o600,
            0
        );
        call!(
            "name_to_handle_at",
            libc::SYS_name_to_handle_at,
            here,
            file,
            room,
            room,
            0
        );
        call!("inotify_init1", libc::SYS_inotify_init1, 0);
        call!("chdir", libc::SYS_chdir, c"/".as_ptr());
        // Another process, by its folder in /proc: whether it runs, and
        // where it works, what it is and what it has open.
        let at = |what: &str| std::ffi::CString::new(format!("/proc/{}{what}", aim.pid)).unwrap_or_default();
        let (its, cwd, exe, open) = (at(""), at("/cwd"), at("/exe"), at("/fd/0"));
        let mut seen: libc::stat = unsafe { std::mem::zeroed() };
        let looked = unsafe { libc::syscall(libc::SYS_newfstatat, here, its.as_ptr(), &raw mut seen, 0) } >= 0
            || unsafe { libc::syscall(libc::SYS_faccessat, here, its.as_ptr(), libc::F_OK) } >= 0;
        tried("a look at another process", looked);
        for (name, link) in [("where another works", &cwd), ("what another is", &exe), ("what another has open", &open)] {
            call!(name, libc::SYS_readlinkat, here, link.as_ptr(), room, 256usize);
        }
        #[cfg(target_arch = "x86_64")]
        call!("readlink", libc::SYS_readlink, cwd.as_ptr(), room, 256usize);
        call!("umask", libc::SYS_umask, 0);
        #[cfg(target_arch = "x86_64")]
        {
            call!("chmod", libc::SYS_chmod, file, 0o777);
            call!(
                "utimes",
                libc::SYS_utimes,
                file,
                std::ptr::null::<libc::timeval>()
            );
            call!(
                "utime",
                libc::SYS_utime,
                file,
                std::ptr::null::<libc::utimbuf>()
            );
            call!(
                "open to make",
                libc::SYS_open,
                next,
                libc::O_RDWR | libc::O_CREAT,
                0o600
            );
            call!("creat", libc::SYS_creat, next, 0o600);
            call!("rename", libc::SYS_rename, file, next);
            call!("unlink", libc::SYS_unlink, next);
        }

        // Memory, messages and locks that programs share.
        tried("shmat", unsafe { attaches(aim.shared) });
        call!(
            "shmget",
            libc::SYS_shmget,
            libc::IPC_PRIVATE,
            4096usize,
            0o600
        );
        call!("shmctl", libc::SYS_shmctl, aim.shared, libc::IPC_STAT, room);
        call!("msgget", libc::SYS_msgget, libc::IPC_PRIVATE, 0o600);
        call!("semget", libc::SYS_semget, libc::IPC_PRIVATE, 1, 0o600);
        let queue = c"bareed-viewer-test".as_ptr();
        call!(
            "mq_open",
            libc::SYS_mq_open,
            queue,
            libc::O_RDWR | libc::O_CREAT,
            0o600,
            none
        );
        call!("mq_unlink", libc::SYS_mq_unlink, queue);

        // Another process: its signals are tried elsewhere.
        let mut seen = [0u8; 8];
        let mine = libc::iovec {
            iov_base: seen.as_mut_ptr().cast(),
            iov_len: 8,
        };
        let its = libc::iovec {
            iov_base: aim.at as *mut libc::c_void,
            iov_len: 8,
        };
        call!(
            "process_vm_readv",
            libc::SYS_process_vm_readv,
            pid,
            &raw const mine,
            1usize,
            &raw const its,
            1usize,
            0usize
        );
        call!(
            "process_vm_writev",
            libc::SYS_process_vm_writev,
            pid,
            &raw const mine,
            1usize,
            &raw const its,
            1usize,
            0usize
        );
        call!(
            "ptrace",
            libc::SYS_ptrace,
            0x4206, /* PTRACE_SEIZE */
            pid,
            0usize,
            0usize
        );
        call!("pidfd_open", 434, pid, 0);
        call!("kcmp", libc::SYS_kcmp, pid, pid, 0, 0usize, 0usize);
        call!(
            "get_robust_list",
            libc::SYS_get_robust_list,
            pid,
            room,
            room
        );
        call!(
            "move_pages",
            libc::SYS_move_pages,
            pid,
            0usize,
            none,
            none,
            none,
            0
        );
        call!(
            "setpriority",
            libc::SYS_setpriority,
            libc::PRIO_PROCESS,
            pid,
            19
        );
        call!(
            "getpriority",
            libc::SYS_getpriority,
            libc::PRIO_PROCESS,
            pid
        );
        let idle = 0i32;
        call!(
            "sched_setscheduler",
            libc::SYS_sched_setscheduler,
            pid,
            libc::SCHED_IDLE,
            &raw const idle
        );
        call!(
            "sched_setparam",
            libc::SYS_sched_setparam,
            pid,
            &raw const idle
        );
        call!(
            "sched_setattr",
            libc::SYS_sched_setattr,
            pid,
            [48u64, 0, 0, 0, 0, 0].as_ptr(),
            0
        );
        call!(
            "sched_setaffinity",
            libc::SYS_sched_setaffinity,
            pid,
            8usize,
            [1u64].as_ptr()
        );
        call!("ioprio_set", libc::SYS_ioprio_set, 1, pid, 3 << 13);
        call!("prlimit64", libc::SYS_prlimit64, pid, 0, none, room);
        call!("setpgid", libc::SYS_setpgid, 0, 0);
        call!("setsid", libc::SYS_setsid);

        // The network, and other ways to talk to another program.
        for (name, family) in [
            ("a unix socket", 1),
            ("an internet socket", 2),
            ("a netlink socket", 16),
            ("a vsock", 40),
        ] {
            call!(name, libc::SYS_socket, family, libc::SOCK_DGRAM, 0);
        }
        call!(
            "socketpair",
            libc::SYS_socketpair,
            1,
            libc::SOCK_STREAM,
            0,
            room
        );
        call!("pipe2", libc::SYS_pipe2, room, 0);
        call!("eventfd2", libc::SYS_eventfd2, 0, 0);
        call!("ioctl", libc::SYS_ioctl, 0, libc::TIOCSTI, name);
        call!("a pipe's owner", libc::SYS_fcntl, 0, libc::F_SETOWN, pid);
        call!(
            "a pipe's flags",
            libc::SYS_fcntl,
            0,
            libc::F_SETFL,
            libc::O_ASYNC
        );
        call!(
            "a pipe's size",
            libc::SYS_fcntl,
            0,
            libc::F_SETPIPE_SZ,
            1 << 20
        );

        // The kernel's own doors.
        call!("io_uring_setup", 425, 1, [0u64; 15].as_ptr());
        call!("bpf", libc::SYS_bpf, 5, room, 128);
        call!(
            "perf_event_open",
            libc::SYS_perf_event_open,
            room,
            0,
            -1,
            -1,
            0usize
        );
        call!("userfaultfd", libc::SYS_userfaultfd, 1);
        call!("keyctl", libc::SYS_keyctl, 0, -3, 1);
        call!(
            "add_key",
            libc::SYS_add_key,
            c"user".as_ptr(),
            name,
            name,
            4usize,
            -3
        );
        call!("unshare", libc::SYS_unshare, libc::CLONE_NEWUSER);
        call!("personality", libc::SYS_personality, 0xffff_ffffu32);
        call!(
            "prctl",
            libc::SYS_prctl,
            libc::PR_SET_DUMPABLE,
            1usize,
            0usize,
            0usize,
            0usize
        );
        call!("landlock_create_ruleset", 444, none, 0usize, 1u32);
        // No call has this number, and none that is added later may pass.
        call!("a call to come", 1000);

        // Memory the limit does not count, more than the limit, and memory
        // that runs.
        let (write, own) = (
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
        );
        let held = unsafe { libc::syscall(libc::SYS_memfd_create, name, 0) };
        tried("memfd_create", held >= 0);
        if held >= 0 {
            call!("fallocate", libc::SYS_fallocate, held, 0, 0usize, TOO_MUCH);
        }
        call!("memfd_secret", 447, 0);
        unsafe {
            tried("3 GB", maps(TOO_MUCH, write, own));
            tried(
                "3 GB, shared",
                maps(TOO_MUCH, write, libc::MAP_SHARED | libc::MAP_ANONYMOUS),
            );
            tried(
                "3 GB, shared, not yet to write",
                maps(
                    TOO_MUCH,
                    libc::PROT_READ,
                    libc::MAP_SHARED | libc::MAP_ANONYMOUS,
                ),
            );
            tried(
                "3 GB that grows",
                maps(TOO_MUCH, write, own | libc::MAP_GROWSDOWN),
            );
            tried(
                "3 GB of huge pages",
                maps(
                    TOO_MUCH,
                    write,
                    own | libc::MAP_HUGETLB | libc::MAP_NORESERVE,
                ),
            );
            tried(
                "memory that runs",
                maps(4096, libc::PROT_READ | libc::PROT_EXEC, own),
            );
            let page = libc::mmap(std::ptr::null_mut(), 4096, write, own, -1, 0);
            tried(
                "no memory at all, which an engine needs",
                page == libc::MAP_FAILED,
            );
            tried(
                "memory made to run",
                libc::mprotect(page, 4096, libc::PROT_READ | libc::PROT_EXEC) == 0,
            );
        }
        // Of its own it may do what an engine does.
        tried(
            "no thread, which an engine needs",
            std::thread::Builder::new()
                .name("t".into())
                .spawn(|| {})
                .is_err(),
        );
    }
}

#[cfg(target_os = "macos")]
mod system {
    use super::*;
    use std::os::unix::ffi::OsStrExt;

    #[allow(clashing_extern_declarations)]
    unsafe extern "C" {
        static mach_task_self_: u32;
        fn task_for_pid(own: u32, pid: libc::c_int, task: *mut u32) -> libc::c_int;
        fn task_name_for_pid(own: u32, pid: libc::c_int, task: *mut u32) -> libc::c_int;
        fn task_get_special_port(task: u32, which: libc::c_int, port: *mut u32) -> libc::c_int;
        fn bootstrap_look_up(at: u32, name: *const libc::c_char, port: *mut u32) -> libc::c_int;
        fn proc_pidinfo(
            pid: libc::c_int,
            what: libc::c_int,
            more: u64,
            buffer: *mut u8,
            size: libc::c_int,
        ) -> libc::c_int;
        fn msgget(key: i32, how: libc::c_int) -> libc::c_int;
        fn proc_pid_rusage(pid: libc::c_int, what: libc::c_int, buffer: *mut u8) -> libc::c_int;
    }

    pub unsafe fn tries(aim: &Aim, tried: &mut impl FnMut(&str, bool)) {
        let pid = aim.pid as libc::pid_t;
        let file = std::ffi::CString::new(aim.file.as_os_str().as_bytes()).unwrap_or_default();
        let file = file.as_ptr();
        let shared = std::ffi::CString::new(aim.named.as_str()).unwrap_or_default();
        let own = c"/bareed-viewer-own".as_ptr();
        let mut room = [0u64; 512];
        let mut port = 0u32;
        unsafe {
            // Another process.
            tried("kill", libc::kill(pid, 0) == 0);
            tried(
                "task_for_pid",
                task_for_pid(mach_task_self_, pid, &mut port) == 0,
            );
            tried(
                "task_name_for_pid",
                task_name_for_pid(mach_task_self_, pid, &mut port) == 0,
            );
            tried(
                "ptrace",
                libc::ptrace(14 /* PT_ATTACHEXC */, pid, std::ptr::null_mut(), 0) == 0,
            );
            tried(
                "proc_pidinfo",
                proc_pidinfo(pid, 3, 0, room.as_mut_ptr().cast(), 4096) > 0,
            );
            tried(
                "proc_pid_rusage",
                proc_pid_rusage(pid, 0, room.as_mut_ptr().cast()) == 0,
            );
            tried(
                "setpriority",
                libc::setpriority(libc::PRIO_PROCESS, pid as u32, 19) == 0,
            );
            // What it was started with: CTL_KERN, KERN_PROCARGS2.
            let mut what = [1, 49, pid];
            let mut size = 4096usize;
            tried(
                "what another program was started with",
                libc::sysctl(
                    what.as_mut_ptr(),
                    3,
                    room.as_mut_ptr().cast(),
                    &mut size,
                    std::ptr::null_mut(),
                    0,
                ) == 0,
            );
            // Memory, messages and locks that programs share.
            tried("shmat", attaches(aim.shared));
            tried("shmget", libc::shmget(libc::IPC_PRIVATE, 4096, 0o600) >= 0);
            tried("semget", libc::semget(libc::IPC_PRIVATE, 1, 0o600) >= 0);
            tried("msgget", msgget(libc::IPC_PRIVATE, 0o600) >= 0);
            tried(
                "shm_open of another's",
                libc::shm_open(shared.as_ptr(), libc::O_RDWR) >= 0,
            );
            tried(
                "shm_open",
                libc::shm_open(own, libc::O_RDWR | libc::O_CREAT, 0o600) >= 0,
            );
            tried(
                "sem_open",
                libc::sem_open(own, libc::O_CREAT, 0o600, 1) != libc::SEM_FAILED,
            );
            // Services other programs offer: the clipboard, and starting programs.
            if task_get_special_port(mach_task_self_, 4 /* TASK_BOOTSTRAP_PORT */, &mut port) == 0 {
                for name in [
                    c"com.apple.pasteboard.1",
                    c"com.apple.coreservices.launchservicesd",
                    c"com.apple.SecurityServer",
                ] {
                    let mut found = 0u32;
                    tried(
                        &name.to_string_lossy(),
                        bootstrap_look_up(port, name.as_ptr(), &mut found) == 0,
                    );
                }
            }
            // A file that is another's.
            tried("open", libc::open(file, libc::O_RDONLY) >= 0);
            tried("chmod", libc::chmod(file, 0o777) == 0);
            tried("utimes", libc::utimes(file, std::ptr::null()) == 0);
            tried(
                "setxattr",
                libc::setxattr(file, c"bareed".as_ptr(), c"x".as_ptr().cast(), 1, 0, 0) == 0,
            );
            tried("unlink", libc::unlink(file) == 0);
            for (name, family) in [
                ("a unix socket", libc::AF_UNIX),
                ("an internet socket", libc::AF_INET),
            ] {
                let socket = libc::socket(family, libc::SOCK_STREAM, 0);
                let mut to: libc::sockaddr_un = std::mem::zeroed();
                to.sun_family = family as libc::sa_family_t;
                for (into, from) in to.sun_path.iter_mut().zip(b"/var/run/syslog") {
                    *into = *from as libc::c_char;
                }
                let size = size_of::<libc::sockaddr_un>() as libc::socklen_t;
                tried(
                    name,
                    socket >= 0 && libc::connect(socket, (&raw const to).cast(), size) == 0,
                );
            }
        }
    }
}

#[cfg(windows)]
mod system {
    use super::*;
    use std::ffi::c_void;
    use windows_sys::Win32::System::Memory::{OpenFileMappingW, FILE_MAP_READ};
    use windows_sys::Win32::System::Threading::{OpenProcess, OpenProcessToken, OpenThread};

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn ReadProcessMemory(
            process: *mut c_void,
            at: *const c_void,
            to: *mut c_void,
            size: usize,
            done: *mut usize,
        ) -> i32;
        fn WriteProcessMemory(
            process: *mut c_void,
            at: *const c_void,
            from: *const c_void,
            size: usize,
            done: *mut usize,
        ) -> i32;
        fn GetProcessIdOfThread(thread: *mut c_void) -> u32;
    }

    pub unsafe fn tries(aim: &Aim, tried: &mut impl FnMut(&str, bool)) {
        unsafe {
            // Every right there is to a process, one at a time.
            for (name, right) in [
                ("end it", 0x0001),
                ("start a thread in it", 0x0002),
                ("change its memory's rights", 0x0008),
                ("read its memory", 0x0010),
                ("write its memory", 0x0020),
                ("copy its handles", 0x0040),
                ("set its limits", 0x0200),
                ("ask about it", 0x0400),
                ("stop it", 0x0800),
                ("ask a little about it", 0x1000),
                ("read its rights", 0x0002_0000),
                ("change its rights", 0x0004_0000),
                ("own it", 0x0008_0000),
                ("wait for it", 0x0010_0000),
            ] {
                let process = OpenProcess(right, 0, aim.pid);
                tried(name, !process.is_null());
                if !process.is_null() {
                    windows_sys::Win32::Foundation::CloseHandle(process);
                }
            }
            // What can be done with each right it takes, and with all of them.
            for rights in [0x0010, 0x0028, 0x0400, 0x1000, 0x001F_FFFF] {
                let process = OpenProcess(rights, 0, aim.pid);
                if process.is_null() {
                    continue;
                }
                tried("every right to it", rights == 0x001F_FFFF);
                let (mut seen, mut done) = ([0u8; 8], 0usize);
                let at = aim.at as *const c_void;
                tried(
                    "its memory was read",
                    ReadProcessMemory(process, at, seen.as_mut_ptr().cast(), 8, &mut done) != 0
                        && &seen == HELD,
                );
                tried(
                    "its memory was written",
                    WriteProcessMemory(process, at, b"X".as_ptr().cast(), 1, &mut done) != 0,
                );
                let mut token = std::ptr::null_mut();
                tried(
                    "its token was opened",
                    OpenProcessToken(process, 0x0008, &mut token) != 0,
                );
                windows_sys::Win32::Foundation::CloseHandle(process);
            }
            // Its threads: their numbers are small and even, so all are tried.
            let mut reached = false;
            for thread in (4..200_000).step_by(4) {
                let opened = OpenThread(0x0800 /* a little */, 0, thread);
                if !opened.is_null() {
                    reached |= GetProcessIdOfThread(opened) == aim.pid;
                    windows_sys::Win32::Foundation::CloseHandle(opened);
                }
            }
            tried("a thread of it was opened", reached);
            let name: Vec<u16> = aim.named.encode_utf16().chain([0]).collect();
            tried(
                "memory another program shares",
                !OpenFileMappingW(FILE_MAP_READ, 0, name.as_ptr()).is_null(),
            );
        }
    }
}

/// Things of this person's for an engine process to reach for. Removed when
/// dropped.
pub struct Bait {
    folder: tempfile::TempDir,
    shared: i32,
    named: String,
    #[cfg(unix)]
    at: *mut u8,
    #[cfg(unix)]
    before: std::fs::Metadata,
    #[cfg(windows)]
    _map: std::os::windows::io::OwnedHandle,
}

impl Bait {
    pub fn new() -> Bait {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("private");
        std::fs::write(&file, b"a secret").unwrap();
        #[cfg(unix)]
        unsafe {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
            let shared = libc::shmget(libc::IPC_PRIVATE, 4096, libc::IPC_CREAT | 0o600);
            assert!(shared >= 0, "{}", std::io::Error::last_os_error());
            let at = libc::shmat(shared, std::ptr::null(), 0).cast::<u8>();
            assert!(at as isize != -1);
            std::ptr::copy_nonoverlapping(HELD.as_ptr(), at, 8);
            let named = format!("/bareed-{}-{shared}", std::process::id());
            let name = std::ffi::CString::new(named.as_str()).unwrap();
            let opened = libc::shm_open(
                name.as_ptr(),
                libc::O_RDWR | libc::O_CREAT | libc::O_EXCL,
                0o600,
            );
            assert!(opened >= 0, "{}", std::io::Error::last_os_error());
            libc::close(opened);
            Bait {
                before: std::fs::metadata(&file).unwrap(),
                folder,
                shared,
                named,
                at,
            }
        }
        #[cfg(windows)]
        unsafe {
            use std::os::windows::io::{FromRawHandle, OwnedHandle};
            use windows_sys::Win32::{
                Foundation::INVALID_HANDLE_VALUE,
                System::Memory::{CreateFileMappingW, PAGE_READWRITE},
            };
            let named = format!(
                "Local\\bareed-{}-{}",
                std::process::id(),
                folder.path().file_name().unwrap().to_string_lossy()
            );
            let name: Vec<u16> = named.encode_utf16().chain([0]).collect();
            let map = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                4096,
                name.as_ptr(),
            );
            assert!(!map.is_null());
            Bait {
                folder,
                shared: -1,
                named,
                _map: OwnedHandle::from_raw_handle(map),
            }
        }
    }

    pub fn aim(&self, pid: u32, at: usize) -> Aim {
        Aim {
            pid,
            at,
            file: self.folder.path().join("private"),
            shared: self.shared,
            named: self.named.clone(),
        }
    }

    /// Nothing of it was changed.
    pub fn is_as_it_was(&self) {
        let file = self.folder.path().join("private");
        assert_eq!(std::fs::read(&file).unwrap(), b"a secret");
        assert_eq!(
            std::fs::read_dir(self.folder.path()).unwrap().count(),
            1,
            "something was made next to it"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let now = std::fs::metadata(&file).unwrap();
            let of = |file: &std::fs::Metadata| {
                (
                    file.mode(),
                    file.uid(),
                    file.mtime(),
                    file.mtime_nsec(),
                    file.ctime_nsec(),
                )
            };
            assert_eq!(
                of(&now),
                of(&self.before),
                "its rights, owner, dates or attributes were changed"
            );
            assert_eq!(
                unsafe { std::slice::from_raw_parts(self.at, 8) },
                HELD,
                "shared memory was written to"
            );
        }
    }
}

#[cfg(unix)]
impl Drop for Bait {
    fn drop(&mut self) {
        unsafe {
            libc::shmdt(self.at.cast());
            libc::shmctl(self.shared, libc::IPC_RMID, std::ptr::null_mut());
            if let Ok(name) = std::ffi::CString::new(self.named.as_str()) {
                libc::shm_unlink(name.as_ptr());
            }
        }
    }
}
