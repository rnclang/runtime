/* A host of two scenarios in libraries, those of library.ll and inventory.ll.
   `cargo xtask abi-test` compiles it with the header of the specification
   (library.md, section 2) and starts it with the paths of both libraries. It
   prints what is wrong and ends with 1. */

#include "library.h"

#include <dlfcn.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <unistd.h>
#ifdef __linux__
#include <sys/prctl.h>
#endif

extern char **environ;

static const runcil_library *site;
static const runcil_library *fleet;
static int failures;

static void check(int good, const char *what) {
    if (!good) {
        printf("wrong: %s\n", what);
        failures++;
    }
}

static runcil_text text(const char *s) {
    runcil_text t = {s, strlen(s)};
    return t;
}

/* A copy of the text with a zero at its end. */
static char *copy(runcil_text t) {
    char *s = malloc(t.length + 1);
    memcpy(s, t.bytes, t.length);
    s[t.length] = 0;
    return s;
}

/* What the function event of a run works with. */
typedef struct host {
    int events;
    int started;
    int cancel;
    runcil_run *run;
    char *last;
} host;

static void on_event(void *context, runcil_text event) {
    host *h = context;
    free(h->last);
    h->last = copy(event);
    h->events++;
    if (strstr(h->last, "\"started\"")) {
        __atomic_store_n(&h->started, 1, __ATOMIC_SEQ_CST);
        if (h->cancel) {
            site->cancel(h->run);
        }
    }
}

/* Performs a run and gives its result, which the caller frees. */
static char *perform(const runcil_library *library, runcil_request request, host *h, int *status) {
    request.event = on_event;
    request.context = h;
    h->run = library->create(&request);
    *status = library->perform(h->run);
    char *result = copy(library->result(h->run));
    library->destroy(h->run);
    return result;
}

static int run(const char *arguments, const char *token, int cancel, const char *contains) {
    runcil_secret secret = {text("token"), text(token)};
    runcil_request request = {text(arguments), &secret, 1, 0, 0, 0, 0};
    host h = {0, 0, cancel, 0, 0};
    int status;
    char *result = perform(site, request, &h, &status);
    int good = strstr(result, contains) != 0;
    if (!good) {
        printf("wrong: status %d and the result %s, without %s\n", status, result, contains);
    }
    if (status != 2) {
        good &= h.events > 1 && strstr(result, h.last) != 0;
    }
    free(h.last);
    free(result);
    return good ? status : -1;
}

static void *many(void *unused) {
    (void)unused;
    long bad = 0;
    for (int i = 0; i < 5; i++) {
        bad += run("{\"pause\": \"0\"}", "t", 0, "\"output\":\"0\"") != 0;
    }
    return (void *)bad;
}

static volatile sig_atomic_t interrupts;

static void on_interrupt(int number) {
    (void)number;
    interrupts++;
}

static void *performs(void *h) {
    return (void *)(long)site->perform(((host *)h)->run);
}

/* A run that the thread of the host cancels, after an interrupt that belongs
   to the host. */
static void canceled_by_a_thread(void) {
    runcil_secret secret = {text("token"), text("t")};
    host h = {0, 0, 0, 0, 0};
    runcil_request request = {text("{\"pause\": \"60\"}"), &secret, 1, 0, 0, on_event, &h};
    h.run = site->create(&request);
    pthread_t thread;
    pthread_create(&thread, 0, performs, &h);
    while (!__atomic_load_n(&h.started, __ATOMIC_SEQ_CST)) {
        usleep(1000);
    }
    kill(getpid(), SIGINT);
    usleep(100000);
    check(site->result(h.run).length == 0, "a result before the end of the run");
    site->cancel(h.run);
    void *status;
    pthread_join(thread, &status);
    check((long)status == 1, "the status of a run that another thread canceled");
    check(interrupts == 1, "the handler of the host got no SIGINT");
    site->destroy(h.run);
    free(h.last);
}

/* What a run must not change in the process. */
typedef struct process {
    struct sigaction actions[NSIG];
    sigset_t mask;
    struct rlimit core, files;
    char **environment;
    char *first;
    char directory[1024];
    mode_t umask;
    int descriptors;
    int dumpable;
} process;

static void look(process *p) {
    memset(p, 0, sizeof *p);
    for (int i = 1; i < NSIG; i++) {
        sigaction(i, 0, &p->actions[i]);
    }
    pthread_sigmask(SIG_BLOCK, 0, &p->mask);
    getrlimit(RLIMIT_CORE, &p->core);
    getrlimit(RLIMIT_NOFILE, &p->files);
    p->environment = environ;
    p->first = getenv("RUNCIL_SECRET_token");
    getcwd(p->directory, sizeof p->directory);
    p->umask = umask(022);
    umask(p->umask);
    for (int fd = 0; fd < 256; fd++) {
        struct stat s;
        p->descriptors += fstat(fd, &s) == 0;
    }
#ifdef __linux__
    p->dumpable = prctl(PR_GET_DUMPABLE);
#endif
}

static void compare(const process *a, const process *b) {
    for (int i = 1; i < NSIG; i++) {
        check(a->actions[i].sa_handler == b->actions[i].sa_handler, "the action of a signal");
    }
    check(memcmp(&a->mask, &b->mask, sizeof a->mask) == 0, "the signal mask");
    check(memcmp(&a->core, &b->core, sizeof a->core) == 0, "the limit of core dumps");
    check(memcmp(&a->files, &b->files, sizeof a->files) == 0, "the limit of open files");
    check(a->environment == b->environment && a->first == b->first, "the environment");
    check(strcmp(a->directory, b->directory) == 0, "the working directory");
    check(a->umask == b->umask, "the file mode mask");
    check(a->descriptors == b->descriptors, "the number of open files");
    check(a->dumpable == b->dumpable, "the attribute dumpable");
}

static const runcil_library *load(const char *path, const char *name) {
    void *handle = dlopen(path, RTLD_NOW | RTLD_LOCAL);
    if (!handle) {
        printf("wrong: %s\n", dlerror());
        exit(1);
    }
    const runcil_library *(*library)(void) = (const runcil_library *(*)(void))dlsym(handle, name);
    if (!library || library()->version != RUNCIL_LIBRARY_VERSION) {
        printf("wrong: the function %s\n", name);
        exit(1);
    }
    return library();
}

int main(int argc, char **argv) {
    if (argc != 4) {
        return 2;
    }
    /* A program ignores SIGPIPE, forbids core dumps and removes this variable. */
    signal(SIGPIPE, SIG_DFL);
    signal(SIGINT, on_interrupt);
    setenv("RUNCIL_SECRET_token", "of the host", 1);
    struct rlimit core;
    getrlimit(RLIMIT_CORE, &core);
    core.rlim_cur = core.rlim_max;
    setrlimit(RLIMIT_CORE, &core);

    site = load(argv[1], "site_library");
    fleet = load(argv[2], "fleet_library");
    process before, after;
    look(&before);

    char *description = copy(site->describe());
    check(strstr(description, "\"token\"") != 0, "the description of the first library");
    check(site->describe().bytes == site->describe().bytes, "the description moves");
    free(description);
    description = copy(fleet->describe());
    check(strstr(description, "\"--limit\"") != 0, "the description of the second library");
    free(description);

    check(run("{\"pause\": \"0\"}", "t", 0, "\"output\":\"0\"") == 0, "a run");
    check(run("{\"pause\": \"0\"}", "t", 0, "\"output\":\"0\"") == 0, "a second run");
    check(run("{\"pose\": \"0\"}", "t", 0, "no parameter \\\"pose\\\"") == 2, "a wrong argument");
    check(run("{\"pause\": \"60\"}", "t", 1, "\"RCL5004\"") == 1, "cancel from an event");

    /* The process ends and does not read its input: the write to the closed
       pipe must not end this program. */
    char *large = malloc(1000001);
    memset(large, 'x', 1000000);
    large[1000000] = 0;
    check(run("{\"pause\": \"0\"}", large, 0, "\"output\":\"0\"") == 0, "an input that nobody reads");
    free(large);

    canceled_by_a_thread();

    pthread_t threads[8];
    for (int i = 0; i < 8; i++) {
        pthread_create(&threads[i], 0, many, 0);
    }
    /* The other library runs at the same time. */
    char option[1200];
    snprintf(option, sizeof option, "--inventory=%s", argv[3]);
    runcil_text options[2] = {text(option), text("--limit=web")};
    for (int i = 0; i < 5; i++) {
        runcil_request request = {text(""), 0, 0, options, 2, 0, 0};
        host h = {0, 0, 0, 0, 0};
        int status;
        char *result = perform(fleet, request, &h, &status);
        check(status == 0 && strstr(result, "\"name\":\"www\"") != 0, "the hosts of a library");
        free(result);
        free(h.last);
    }
    for (int i = 0; i < 8; i++) {
        void *bad;
        pthread_join(threads[i], &bad);
        check(bad == 0, "runs at the same time");
    }

    site->destroy(0);
    look(&after);
    compare(&before, &after);
    return failures != 0;
}
