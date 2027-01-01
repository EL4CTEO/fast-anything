/* fast-anything: watches one run of a C or C++ program on Linux and macOS. Loaded before the program, it looks at
   the stack every 2 ms of processor time, and times the calls in which a thread waits. What it saw is written to
   the file FAST_ANYTHING_WATCH names when the program ends. */
#define _GNU_SOURCE
#define _DARWIN_C_SOURCE
#include <dlfcn.h>
#include <stdarg.h>
#include <errno.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <time.h>
#include <sys/ucontext.h>
#include <unistd.h>
#ifdef __APPLE__
#include <mach-o/dyld.h>
#include <mach-o/loader.h>
#else
#include <execinfo.h>
#include <link.h>
#include <linux/futex.h>
#include <sys/syscall.h>
#endif

#define DEPTH 64
#define WORDS (32L << 20)
#define HEAD 5
/* A call shorter than this is the work of the system, which the looks at the stack see. */
#define SHORT 200000

static long *seen;
static long used, lost;
static volatile int on;
static pid_t self;
static long long began;
static __thread int within;

static long long now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000000000LL + t.tv_nsec;
}

static long thread(void) {
#ifdef __APPLE__
    uint64_t id = 0;
    pthread_threadid_np(NULL, &id);
    return (long)id;
#else
    return syscall(SYS_gettid);
#endif
}

/* One record: what, thread, start, length and the number of addresses, then these, the innermost first. */
static void keep(const char *what, long long from, long long took, void **at, int n) {
    long place = __atomic_fetch_add(&used, HEAD + n, __ATOMIC_RELAXED);
    if (place + HEAD + n > WORDS) {
        __atomic_fetch_add(&lost, 1, __ATOMIC_RELAXED);
        return;
    }
    long *to = seen + place;
    to[1] = thread();
    to[2] = (long)(from - began);
    to[3] = (long)took;
    to[4] = n;
    for (int i = 0; i < n; i++) to[HEAD + i] = (long)at[i];
    __atomic_store_n(&to[0], what ? (long)what : 1, __ATOMIC_RELEASE);
}

/* Who called, without the innermost `skip` callers, which are of this file and stay functions for that.
   The return addresses point after the call: one less is in it. */
__attribute__((noinline)) static int callers(void **at, int skip) {
#ifdef __APPLE__
    void **frame = __builtin_frame_address(0);
    char *top = pthread_get_stackaddr_np(pthread_self());
    int n = 0;
    while (n < DEPTH && (char *)frame < top && frame) {
        void **next = (void **)frame[0];
        if (skip-- <= 0) at[n++] = (char *)((unsigned long)frame[1] & 0x7fffffffffffUL) - 1;
        if (next <= frame) break;
        frame = next;
    }
    return n;
#else
    void *all[DEPTH + 4];
    int n = backtrace(all, DEPTH), out = 0;
    for (int i = skip + 1; i < n; i++) at[out++] = (char *)all[i] - 1;
    return out;
#endif
}

static void look(int sig, siginfo_t *info, void *context) {
    (void)sig;
    (void)info;
    if (!on) return;
    int error = errno;
    ucontext_t *c = context;
    void *at[DEPTH + 4];
    int n = 0;
#ifdef __APPLE__
#ifdef __aarch64__
    at[n++] = (void *)c->uc_mcontext->__ss.__pc;
    /* A function that calls no other has no frame: who called it stands only here. `finish` tells. */
    at[n++] = (char *)((unsigned long)c->uc_mcontext->__ss.__lr & 0x7fffffffffffUL) - 1;
    void **frame = (void **)c->uc_mcontext->__ss.__fp;
#else
    at[n++] = (void *)c->uc_mcontext->__ss.__rip;
    void **frame = (void **)c->uc_mcontext->__ss.__rbp;
#endif
    char *top = pthread_get_stackaddr_np(pthread_self());
    char *here = (char *)&frame;
    while (n < DEPTH && (char *)frame > here && (char *)frame < top - 16) {
        void **next = (void **)frame[0];
        if (!frame[1]) break;
        at[n++] = (char *)((unsigned long)frame[1] & 0x7fffffffffffUL) - 1;
        if (next <= frame) break;
        frame = next;
    }
#else
#if defined(__x86_64__)
    void *pc = (void *)c->uc_mcontext.gregs[REG_RIP];
#elif defined(__aarch64__)
    void *pc = (void *)c->uc_mcontext.pc;
#else
    void *pc = NULL;
#endif
    void *all[DEPTH + 4];
    int count = backtrace(all, DEPTH), first = 0;
    while (first < count && all[first] != pc) first++;
    at[n++] = pc;
    for (int i = first + 1; i < count; i++) at[n++] = (char *)all[i] - 1;
#endif
    keep(NULL, now(), 0, at, n);
    errno = error;
}

__attribute__((noinline)) static void waited(const char *what, long long from, long long least) {
    long long took = now() - from;
    if (!on || took < least) return;
    int error = errno;
    void *at[DEPTH + 4];
    keep(what, from, took, at, callers(at, 2));
    errno = error;
}

#ifdef __APPLE__
#define REAL(name) name
#define OWN(name) fa_##name
#define INSTEAD(name) \
    __attribute__((used, section("__DATA,__interpose"))) static struct { const void *by, *of; } swap_##name = { \
        (const void *)(unsigned long)&fa_##name, (const void *)(unsigned long)&name};
#define NEXT(name)
#else
#define REAL(name) (real_##name ? real_##name : (real_##name = find(#name)))
#define OWN(name) name
#define INSTEAD(name)
#define NEXT(name) static __typeof__(name) *real_##name;
static void *find(const char *name) {
    /* These have an older form of the same name, which must not be the one that is found. */
    void *found = strncmp(name, "pthread_cond_", 13) ? NULL : dlvsym(RTLD_NEXT, name, "GLIBC_2.3.2");
    return found ? found : dlsym(RTLD_NEXT, name);
}
#endif

/* A call inside another that is timed is part of it. */
#define TIMED(type, name, least, takes, gives) \
    NEXT(name) \
    type OWN(name) takes { \
        if (within || !on) return REAL(name) gives; \
        within = 1; \
        long long from = now(); \
        type got = REAL(name) gives; \
        waited(#name, from, least); \
        within = 0; \
        return got; \
    } \
    INSTEAD(name)

TIMED(unsigned, sleep, 0, (unsigned s), (s))
TIMED(int, usleep, 0, (useconds_t us), (us))
TIMED(int, nanosleep, 0, (const struct timespec *a, struct timespec *b), (a, b))
#ifndef __APPLE__
TIMED(int, clock_nanosleep, 0, (clockid_t c, int f, const struct timespec *a, struct timespec *b), (c, f, a, b))
#endif
TIMED(int, pthread_join, 0, (pthread_t t, void **r), (t, r))
TIMED(int, pthread_cond_wait, 0, (pthread_cond_t *c, pthread_mutex_t *m), (c, m))
TIMED(int, pthread_cond_timedwait, 0, (pthread_cond_t *c, pthread_mutex_t *m, const struct timespec *t), (c, m, t))
TIMED(int, system, 0, (const char *c), (c))
TIMED(FILE *, popen, 0, (const char *c, const char *m), (c, m))
TIMED(int, pclose, 0, (FILE *f), (f))
TIMED(pid_t, waitpid, 0, (pid_t p, int *s, int o), (p, s, o))
TIMED(ssize_t, read, SHORT, (int f, void *b, size_t n), (f, b, n))
TIMED(size_t, fread, SHORT, (void *b, size_t s, size_t n, FILE *f), (b, s, n, f))
TIMED(char *, fgets, SHORT, (char *b, int n, FILE *f), (b, n, f))
TIMED(FILE *, fopen, SHORT, (const char *p, const char *m), (p, m))
TIMED(ssize_t, recv, SHORT, (int f, void *b, size_t n, int o), (f, b, n, o))
TIMED(int, connect, SHORT, (int f, const struct sockaddr *a, socklen_t n), (f, a, n))
TIMED(int, poll, SHORT, (struct pollfd *f, nfds_t n, int t), (f, n, t))

TIMED(int, waitid, 0, (idtype_t k, id_t i, siginfo_t *s, int o), (k, i, s, o))
TIMED(int, posix_spawn, 0,
    (pid_t *p, const char *c, const posix_spawn_file_actions_t *f, const posix_spawnattr_t *a, char *const *v,
        char *const *e), (p, c, f, a, v, e))
TIMED(int, posix_spawnp, 0,
    (pid_t *p, const char *c, const posix_spawn_file_actions_t *f, const posix_spawnattr_t *a, char *const *v,
        char *const *e), (p, c, f, a, v, e))

/* What languages with locks of their own wait with. */
#ifdef __APPLE__
extern int os_sync_wait_on_address(void *, uint64_t, size_t, uint32_t) __attribute__((weak_import));
extern int os_sync_wait_on_address_with_timeout(void *, uint64_t, size_t, uint32_t, uint32_t, uint64_t)
    __attribute__((weak_import));
TIMED(int, os_sync_wait_on_address, 0, (void *a, uint64_t v, size_t n, uint32_t f), (a, v, n, f))
TIMED(int, os_sync_wait_on_address_with_timeout, 0,
    (void *a, uint64_t v, size_t n, uint32_t f, uint32_t c, uint64_t t), (a, v, n, f, c, t))
#else
TIMED(int, ppoll, SHORT, (struct pollfd *f, nfds_t n, const struct timespec *t, const sigset_t *s), (f, n, t, s))

NEXT(syscall)
long syscall(long call, ...) {
    va_list all;
    va_start(all, call);
    long a = va_arg(all, long), b = va_arg(all, long), c = va_arg(all, long), d = va_arg(all, long);
    long e = va_arg(all, long), f = va_arg(all, long);
    va_end(all);
    int op = (int)b & FUTEX_CMD_MASK, waits = call == SYS_futex && (op == FUTEX_WAIT || op == FUTEX_WAIT_BITSET);
    if (!waits || within || !on) return REAL(syscall)(call, a, b, c, d, e, f);
    within = 1;
    long long from = now();
    long got = REAL(syscall)(call, a, b, c, d, e, f);
    waited("futex", from, 0);
    within = 0;
    return got;
}
#endif

NEXT(pthread_mutex_lock)
int OWN(pthread_mutex_lock)(pthread_mutex_t *m) {
    if (within || !on) return REAL(pthread_mutex_lock)(m);
    int got = pthread_mutex_trylock(m);
    if (got != EBUSY) return got;
    within = 1;
    long long from = now();
    got = REAL(pthread_mutex_lock)(m);
    waited("pthread_mutex_lock", from, 0);
    within = 0;
    return got;
}
INSTEAD(pthread_mutex_lock)

/* Where the program itself was loaded, to tell its addresses as its file has them. */
static long slide;
#ifdef __APPLE__
static const void *base;
#else
static long low = -1, high;
static int first(struct dl_phdr_info *info, size_t size, void *data) {
    (void)size;
    (void)data;
    slide = (long)info->dlpi_addr;
    for (int i = 0; i < info->dlpi_phnum; i++) {
        if (info->dlpi_phdr[i].p_type != PT_LOAD) continue;
        long from = slide + (long)info->dlpi_phdr[i].p_vaddr, to = from + (long)info->dlpi_phdr[i].p_memsz;
        if (low < 0 || from < low) low = from;
        if (to > high) high = to;
    }
    return 1;
}
#endif

#if defined(__APPLE__) && defined(__aarch64__)
/* Whether the second address is in another function than the first, which then was called from there. Else it is
   left from an earlier call, or stands in the frame too. */
static int called(const long *at, long n) {
    Dl_info here, there;
    if ((n > 2 && at[1] == at[2]) || !dladdr((void *)at[0], &here) || !dladdr((void *)at[1], &there)) return 0;
    return here.dli_saddr != there.dli_saddr;
}
#endif

static int order(const void *a, const void *b) {
    long x = *(const long *)a, y = *(const long *)b;
    return (x > y) - (x < y);
}

__attribute__((constructor)) static void begin(void) {
    const char *path = getenv("FAST_ANYTHING_WATCH");
    if (!path) return;
    /* The programs it starts are their own. */
    unsetenv("LD_PRELOAD");
    unsetenv("DYLD_INSERT_LIBRARIES");
    seen = mmap(NULL, WORDS * sizeof(long), PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON | MAP_NORESERVE, -1, 0);
    if (seen == MAP_FAILED) return;
    self = getpid();
    began = now();
#ifndef __APPLE__
    /* The first call loads a library, which a signal handler must not do. */
    void *warm[2];
    backtrace(warm, 2);
#endif
    struct sigaction act;
    memset(&act, 0, sizeof act);
    act.sa_sigaction = look;
    act.sa_flags = SA_RESTART | SA_SIGINFO;
    sigaction(SIGPROF, &act, NULL);
    struct itimerval each = {{0, 2000}, {0, 2000}};
    on = 1;
    setitimer(ITIMER_PROF, &each, NULL);
}

__attribute__((destructor)) static void finish(void) {
    if (!on || getpid() != self) return;
    on = 0;
    struct itimerval none;
    memset(&none, 0, sizeof none);
    setitimer(ITIMER_PROF, &none, NULL);
    long long ended = now() - began;
    within = 1;
    FILE *out = fopen(getenv("FAST_ANYTHING_WATCH"), "w");
    if (!out) return;
#ifdef __APPLE__
    for (uint32_t i = 0; i < _dyld_image_count(); i++) {
        if (_dyld_get_image_header(i)->filetype != MH_EXECUTE) continue;
        base = _dyld_get_image_header(i);
        slide = (long)_dyld_get_image_vmaddr_slide(i);
    }
#else
    dl_iterate_phdr(first, NULL);
#endif
    fprintf(out, "t %lld %ld\n", ended, lost);
    long end = used < WORDS ? used : WORDS, all = 0;
    long *each = malloc((size_t)(end + 1) * sizeof(long));
    for (long at = 0; each && at + HEAD <= end;) {
        long *r = seen + at, n = r[4];
        if (n <= 0 && !r[0]) break;
        if (at + HEAD + n > end) break;
        if (r[0]) {
            fprintf(out, "s %s %ld %ld %ld", r[0] == 1 ? "-" : (const char *)r[0], r[1], r[2], r[3]);
            for (long i = 0; i < n; i++) {
#if defined(__APPLE__) && defined(__aarch64__)
                if (i == 1 && r[0] == 1 && !called(r + HEAD, n)) continue;
#endif
                fprintf(out, " %lx", (unsigned long)r[HEAD + i]);
                each[all++] = r[HEAD + i];
            }
            fputc('\n', out);
        }
        at += HEAD + n;
    }
    if (each) {
        qsort(each, (size_t)all, sizeof(long), order);
        for (long i = 0; i < all; i++) {
            if (i && each[i] == each[i - 1]) continue;
            Dl_info info;
            memset(&info, 0, sizeof info);
            int known = dladdr((void *)each[i], &info);
            const char *name = known && info.dli_sname ? info.dli_sname : "";
#ifdef __APPLE__
            int own = known && info.dli_fbase == base;
#else
            int own = each[i] >= low && each[i] < high;
#endif
            fprintf(out, "n %lx %c %lx %s\n", (unsigned long)each[i], own ? 'm' : 'x',
                (unsigned long)(each[i] - (own ? slide : 0)), name);
        }
    }
    fclose(out);
}
