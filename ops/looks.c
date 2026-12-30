/* Writes down what a test program looks at, for beside.py to tell whether it could come out otherwise than the last
   time (README.md, The tests' runner). The file LOOKED_AT names gets each path the program opens, lists or asks after
   under one of the folders LOOKED_UNDER names, a colon between them, whether something was there or not, and where an
   opened one really lies, absolute; and each name it asks its environment for, a = before it. A NUL ends each. The
   file's first byte says whether they are all: '?' as beside.py makes it, a NUL once this is loaded, and '!' for good
   as the program starts another, whose looks nobody writes down, or a word cannot be written. It is mapped, so that it
   can be said by a program that has forked, holds every descriptor it may or can reach no file any more. */
#define _GNU_SOURCE
#include <dirent.h>
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <spawn.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

#define EACH(DOES) \
    DOES(open) DOES(open64) DOES(openat) DOES(openat64) DOES(fopen) DOES(fopen64) DOES(opendir) \
    DOES(stat) DOES(stat64) DOES(lstat) DOES(lstat64) DOES(fstatat) DOES(fstatat64) DOES(statx) \
    DOES(access) DOES(faccessat) DOES(link) DOES(linkat) DOES(readlink) DOES(readlinkat) DOES(realpath) DOES(getenv) \
    DOES(execve) DOES(execv) DOES(execvp) DOES(execvpe) DOES(fexecve) DOES(execveat) DOES(posix_spawn) DOES(posix_spawnp)

#define DECLARED(name) static __typeof__(&name) libc_##name;
EACH(DECLARED)

static char looked_at[PATH_MAX], looked_under[4 * PATH_MAX], *are_all;

static void writes(const char *word, size_t length) {
    int file = syscall(SYS_openat, AT_FDCWD, looked_at, O_WRONLY | O_APPEND | O_CLOEXEC);
    ssize_t written = file < 0 ? -1 : syscall(SYS_write, file, word, length);
    if (file >= 0) syscall(SYS_close, file);
    if (written != (ssize_t)length) *are_all = '!';
}

/* libc's own of each name, found before the program starts: one that has forked may not look them up. */
__attribute__((constructor)) static void begins(void) {
    if (libc_open) return;
#define FOUND(name) libc_##name = (__typeof__(&name))dlsym(RTLD_NEXT, #name);
    EACH(FOUND)
    const char *at = libc_getenv("LOOKED_AT"), *under = libc_getenv("LOOKED_UNDER");
    int is_asked = at && under && strlen(at) < sizeof looked_at && strlen(under) < sizeof looked_under;
    int file = is_asked ? syscall(SYS_openat, AT_FDCWD, at, O_RDWR | O_CLOEXEC) : -1;
    if (file < 0) return;
    are_all = mmap(NULL, 1, PROT_READ | PROT_WRITE, MAP_SHARED, file, 0);
    syscall(SYS_close, file);
    if (are_all == MAP_FAILED) return;
    if (*are_all == '?') *are_all = 0;
    strcpy(looked_under, under);
    strcpy(looked_at, at);
}

static int is_under(const char *path) {
    for (const char *folder = looked_under; *folder;) {
        size_t length = strcspn(folder, ":");
        if (length && !strncmp(path, folder, length) && (path[length] == '/' || !path[length])) return 1;
        folder += length + (folder[length] == ':');
    }
    return 0;
}

static ssize_t folder_of(int at, char *folder) {
    if (at == AT_FDCWD) return syscall(SYS_getcwd, folder, PATH_MAX) - 1;
    char link[32];
    snprintf(link, sizeof link, "/proc/self/fd/%d", at);
    return syscall(SYS_readlinkat, AT_FDCWD, link, folder, PATH_MAX);
}

static void looks(int at, const char *path) {
    begins();
    if (!*looked_at || !path || !*path) return;
    int before = errno;
    char whole[2 * PATH_MAX + 2];
    ssize_t length = 0;
    size_t named = strnlen(path, PATH_MAX);
    if (*path != '/') {
        length = folder_of(at, whole);
        if (length > 0) whole[length++] = '/';
    }
    if (length >= 0 && named < PATH_MAX) {
        memcpy(whole + length, path, named + 1);
        if (is_under(whole)) writes(whole, length + named + 1);
    }
    errno = before;
}

static void opened(int file) {
    if (!*looked_at || file < 0) return;
    int before = errno;
    char lies[PATH_MAX + 1];
    ssize_t length = folder_of(file, lies);
    if (length > 0) {
        lies[length] = 0;
        looks(AT_FDCWD, lies);
    }
    errno = before;
}

#define OPENS(name, folder, parameters, arguments) \
    int name parameters { \
        mode_t mode = 0; \
        if (flags & O_CREAT || (flags & O_TMPFILE) == O_TMPFILE) { \
            va_list rest; \
            va_start(rest, flags); \
            mode = va_arg(rest, mode_t); \
            va_end(rest); \
        } \
        looks(folder, path); \
        int file = libc_##name arguments; \
        opened(file); \
        return file; \
    }
OPENS(open, AT_FDCWD, (const char *path, int flags, ...), (path, flags, mode))
OPENS(open64, AT_FDCWD, (const char *path, int flags, ...), (path, flags, mode))
OPENS(openat, at, (int at, const char *path, int flags, ...), (at, path, flags, mode))
OPENS(openat64, at, (int at, const char *path, int flags, ...), (at, path, flags, mode))

#define STREAMS(name) \
    FILE *name(const char *restrict path, const char *restrict mode) { \
        looks(AT_FDCWD, path); \
        FILE *file = libc_##name(path, mode); \
        if (file) opened(fileno(file)); \
        return file; \
    }
STREAMS(fopen)
STREAMS(fopen64)

DIR *opendir(const char *path) {
    looks(AT_FDCWD, path);
    DIR *folder = libc_opendir(path);
    if (folder) opened(dirfd(folder));
    return folder;
}

#define ASKS(returned, name, folder, parameters, arguments) \
    returned name parameters { \
        looks(folder, path); \
        return libc_##name arguments; \
    }
ASKS(int, stat, AT_FDCWD, (const char *restrict path, struct stat *restrict about), (path, about))
ASKS(int, stat64, AT_FDCWD, (const char *restrict path, struct stat64 *restrict about), (path, about))
ASKS(int, lstat, AT_FDCWD, (const char *restrict path, struct stat *restrict about), (path, about))
ASKS(int, lstat64, AT_FDCWD, (const char *restrict path, struct stat64 *restrict about), (path, about))
ASKS(int, fstatat, at, (int at, const char *restrict path, struct stat *restrict about, int flags), (at, path, about, flags))
ASKS(int, fstatat64, at, (int at, const char *restrict path, struct stat64 *restrict about, int flags), (at, path, about, flags))
ASKS(int, statx, at, (int at, const char *restrict path, int flags, unsigned int asked, struct statx *restrict about), (at, path, flags, asked, about))
ASKS(int, access, AT_FDCWD, (const char *path, int mode), (path, mode))
ASKS(int, faccessat, at, (int at, const char *path, int mode, int flags), (at, path, mode, flags))
ASKS(int, link, AT_FDCWD, (const char *path, const char *to), (path, to))
ASKS(int, linkat, at, (int at, const char *path, int into, const char *to, int flags), (at, path, into, to, flags))
ASKS(ssize_t, readlink, AT_FDCWD, (const char *restrict path, char *restrict to, size_t length), (path, to, length))
ASKS(ssize_t, readlinkat, at, (int at, const char *restrict path, char *restrict to, size_t length), (at, path, to, length))
ASKS(char *, realpath, AT_FDCWD, (const char *restrict path, char *restrict to), (path, to))

char *getenv(const char *name) {
    begins();
    char word[NAME_MAX];
    int length = *looked_at ? snprintf(word, sizeof word, "=%s", name) : 0;
    if (length >= (int)sizeof word) *are_all = '!';
    else if (length) writes(word, length + 1);
    return libc_getenv(name);
}

#define STARTS(name, parameters, arguments) \
    int name parameters { \
        begins(); \
        if (*looked_at) *are_all = '!'; \
        return libc_##name arguments; \
    }
STARTS(execve, (const char *path, char *const argv[], char *const env[]), (path, argv, env))
STARTS(execv, (const char *path, char *const argv[]), (path, argv))
STARTS(execvp, (const char *name, char *const argv[]), (name, argv))
STARTS(execvpe, (const char *name, char *const argv[], char *const env[]), (name, argv, env))
STARTS(fexecve, (int file, char *const argv[], char *const env[]), (file, argv, env))
STARTS(execveat, (int at, const char *path, char *const argv[], char *const env[], int flags), (at, path, argv, env, flags))
STARTS(posix_spawn,
    (pid_t *restrict pid, const char *restrict path, const posix_spawn_file_actions_t *restrict actions,
     const posix_spawnattr_t *restrict about, char *const argv[restrict], char *const env[restrict]),
    (pid, path, actions, about, argv, env))
STARTS(posix_spawnp,
    (pid_t *restrict pid, const char *restrict name, const posix_spawn_file_actions_t *restrict actions,
     const posix_spawnattr_t *restrict about, char *const argv[restrict], char *const env[restrict]),
    (pid, name, actions, about, argv, env))
