/* musl on 64-bit archs has no glibc-style *64 aliases (off_t is already 64-bit).
   Rust's std references them, so provide thin aliases for the ARM64 build. */
#define _GNU_SOURCE
#include <unistd.h>
#include <fcntl.h>
#include <sys/stat.h>
#include <sys/mman.h>
#include <dirent.h>
#include <stdarg.h>

off_t lseek64(int fd, off_t o, int w) { return lseek(fd, o, w); }
int ftruncate64(int fd, off_t l) { return ftruncate(fd, l); }
void *mmap64(void *a, size_t l, int p, int f, int fd, off_t o) { return mmap(a, l, p, f, fd, o); }
int open64(const char *p, int f, ...) { va_list ap; va_start(ap, f); unsigned m = va_arg(ap, unsigned); va_end(ap); return open(p, f, m); }
int openat64(int d, const char *p, int f, ...) { va_list ap; va_start(ap, f); unsigned m = va_arg(ap, unsigned); va_end(ap); return openat(d, p, f, m); }
int stat64(const char *p, struct stat *st) { return stat(p, st); }
int fstat64(int fd, struct stat *st) { return fstat(fd, st); }
int lstat64(const char *p, struct stat *st) { return lstat(p, st); }
int fstatat64(int d, const char *p, struct stat *st, int f) { return fstatat(d, p, st, f); }
struct dirent *readdir64(DIR *d) { return readdir(d); }
const char *gnu_get_libc_version(void) { return "2.38"; }
/* glibc resolver hook referenced by Rust std's net code; musl has no equivalent. */
int __res_init(void) { return 0; }
