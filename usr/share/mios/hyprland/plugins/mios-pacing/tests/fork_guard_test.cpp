// AI-hint: Host test of the fork guard: what a pinned process starts gets every core, the process itself stays pinned.
// Run by `make test` (no compositor SDK) and tests/test-compositor-priority.py.
#include "../fork_guard.hpp"

#include <cstdio>
#include <fstream>
#include <string>
#include <sys/wait.h>

static int failures = 0;
#define CHECK(x)                                                                                                                                                                   \
    do {                                                                                                                                                                           \
        if (!(x)) {                                                                                                                                                                \
            std::fprintf(stderr, "FAIL %s:%d: %s\n", __FILE__, __LINE__, #x);                                                                                                      \
            ++failures;                                                                                                                                                            \
        }                                                                                                                                                                          \
    } while (0)

static int cores() {
    cpu_set_t s;
    sched_getaffinity(0, sizeof(s), &s);
    return CPU_COUNT(&s);
}

static int coresOfChild() {
    const pid_t PID = fork();
    if (PID == 0)
        _exit(cores());
    int status = 0;
    waitpid(PID, &status, 0);
    return WEXITSTATUS(status);
}

static void pinMain() {
    cpu_set_t s, one;
    sched_getaffinity(0, sizeof(s), &s);
    CPU_ZERO(&one);
    for (int i = 0; i < CPU_SETSIZE; ++i)
        if (CPU_ISSET(i, &s)) {
            CPU_SET(i, &one);
            break;
        }
    sched_setaffinity(0, sizeof(one), &one);
}

static bool marked() {
    std::ifstream f("/proc/self/maps");
    for (std::string l; std::getline(f, l);)
        if (l.find("/memfd:mios-fork-guard") != std::string::npos)
            return true;
    return false;
}

int main() {
    const int ALL = cores();
    if (ALL < 2) {
        std::puts("fork guard: needs two cores, skipped");
        return 0;
    }
    CHECK(!marked());
    CHECK(MiosForkGuard::arm());
    CHECK(marked());
    pinMain();
    CHECK(cores() == 1);
    CHECK(coresOfChild() == ALL);
    CHECK(cores() == 1);
    // unloaded while pinned: the process is free again before the guard is gone
    MiosForkGuard::disarm();
    CHECK(!marked());
    CHECK(cores() == ALL);
    // loaded again
    CHECK(MiosForkGuard::arm());
    pinMain();
    CHECK(coresOfChild() == ALL);
    MiosForkGuard::disarm();
    CHECK(cores() == ALL);
    std::puts(failures ? "fork guard: FAILED" : "fork guard: ok");
    return failures ? 1 : 0;
}
