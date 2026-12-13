// macOS experiment for sarko (run on a Mac; Apple Silicon is the case that matters).
// Question: can a content process be launched so its own image loads at the same address
// every time (so code pointers inside a hibernated arena stay valid), and can we map a
// snapshot copy-on-write at a fixed address?
//
//   clang -O1 aslr_check.c -o aslr_check && ./aslr_check
//   codesign -s - -o runtime -f aslr_check && ./aslr_check     (hardened runtime)
//
// Paste the full output back.
#include <dlfcn.h>
#include <fcntl.h>
#include <mach-o/dyld.h>
#include <spawn.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

#ifndef _POSIX_SPAWN_DISABLE_ASLR
#define _POSIX_SPAWN_DISABLE_ASLR 0x0100 /* private; value from Apple's lldb sources */
#endif

extern char **environ;
static const uintptr_t ARENA = 0x100000000000ull; /* sarko slot 0 */

static int report(void) {
    printf("  main=%p slide=%#lx printf=%p malloc_obj=%p\n", (void *)&report,
           (unsigned long)_dyld_get_image_vmaddr_slide(0), (void *)&printf, malloc(16));
    /* Fixed-address copy-on-write mapping of a file, as a revive would do. */
    char path[] = "/tmp/sarko-snap-XXXXXX";
    int fd = mkstemp(path);
    char page[16384];
    memset(page, 0x5a, sizeof page);
    write(fd, page, sizeof page);
    void *hint = (void *)ARENA;
    void *p = mmap(hint, sizeof page, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_FIXED, fd, 0);
    int ok = p == hint && ((unsigned char *)p)[100] == 0x5a;
    if (ok) ((unsigned char *)p)[100] = 1; /* copy-on-write must not touch the file */
    unsigned char back = 0;
    pread(fd, &back, 1, 100);
    printf("  fixed COW map at %p: %s, file unchanged: %s\n", p, ok ? "ok" : "FAILED",
           back == 0x5a ? "yes" : "NO");
    close(fd);
    unlink(path);
    return 0;
}

static void spawn_child(int disable_aslr) {
    posix_spawnattr_t attr;
    posix_spawnattr_init(&attr);
    if (disable_aslr) posix_spawnattr_setflags(&attr, _POSIX_SPAWN_DISABLE_ASLR);
    char self[4096];
    uint32_t n = sizeof self;
    _NSGetExecutablePath(self, &n);
    char *argv[] = {self, "--child", NULL};
    pid_t pid;
    int rc = posix_spawn(&pid, self, NULL, &attr, argv, environ);
    if (rc != 0) {
        printf("  posix_spawn failed: %s\n", strerror(rc));
        return;
    }
    int status;
    waitpid(pid, &status, 0);
    posix_spawnattr_destroy(&attr);
}

int main(int argc, char **argv) {
    if (argc > 1 && strcmp(argv[1], "--child") == 0) return report();
#if defined(__aarch64__)
    printf("arch: arm64\n");
#else
    printf("arch: x86_64\n");
#endif
    for (int i = 0; i < 2; i++) {
        printf("child %d, ASLR on:\n", i);
        spawn_child(0);
    }
    for (int i = 0; i < 2; i++) {
        printf("child %d, ASLR disabled via spawn flag:\n", i);
        spawn_child(1);
    }
    printf("Expected for sarko: with the flag, 'main' and 'slide' identical across children\n"
           "(slide 0). 'printf' is in the dyld shared cache: identical within one boot is fine,\n"
           "arenas must never point there anyway.\n");
    return 0;
}
