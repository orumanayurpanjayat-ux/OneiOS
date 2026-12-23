// SPDX-License-Identifier: GPL-3.0-or-later
// Guest regression for iDroid #478 and #1748. Run with "phone ikernel ipccheck".
#include <errno.h>
#include <fcntl.h>
#include <mach/mach.h>
#include <semaphore.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

static const char *permits(void)
{
    char name[32];
    snprintf(name, sizeof name, "/oneios-ipc-%d", getpid());
    sem_t *sem = sem_open(name, O_CREAT | O_EXCL, 0600, 0);
    if (sem == SEM_FAILED)
        return "open";
    const char *result = "ok";
    if (sem_unlink(name) != 0)
        result = "unlink";
    else if (sem_trywait(sem) != -1 || errno != EAGAIN)
        result = "initial-count";
    else if (sem_post(sem) != 0 || sem_trywait(sem) != 0)
        result = "missing-permit";
    else if (sem_trywait(sem) != -1 || errno != EAGAIN)
        result = "extra-permit";
    if (sem_close(sem) != 0)
        return "close";
    return result;
}

// Private Darwin BSD calls from iKernel's trap table. CREATE2 with JOINABLE returns
// the send right in the 16-byte layout used by bsd_misc::work_interval_ctl.
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
static mach_port_t work_interval(void)
{
    struct { uint64_t id; mach_port_t port; uint32_t flags; } p = {.flags = 1};
    return syscall(499, 4, 0, &p, sizeof p) == 0 ? p.port : MACH_PORT_NULL;
}

static mach_port_t audit_session(void)
{
    return (mach_port_t)syscall(428);
}
#pragma clang diagnostic pop

static const char *release(mach_port_t port)
{
    mach_port_t self = mach_task_self();
    mach_port_urefs_t refs = 0;
    if (!MACH_PORT_VALID(port) || mach_port_get_refs(self, port, MACH_PORT_RIGHT_SEND, &refs) || refs != 1)
        return "create";
    if (mach_port_mod_refs(self, port, MACH_PORT_RIGHT_SEND, 1) || mach_port_deallocate(self, port))
        return "drop-copy";
    if (mach_port_get_refs(self, port, MACH_PORT_RIGHT_SEND, &refs) || refs != 1)
        return "lost-original";
    if (mach_port_deallocate(self, port))
        return "deallocate";
    if (mach_port_get_refs(self, port, MACH_PORT_RIGHT_SEND, &refs) != KERN_INVALID_NAME)
        return "retained-name";
    return "ok";
}

int main(void)
{
    const char *sem = permits();
    const char *work = release(work_interval());
    const char *audit = release(audit_session());
    if (strcmp(sem, "ok") || strcmp(work, "ok") || strcmp(audit, "ok")) {
        fprintf(stderr, "ipccheck fail semaphore=%s work_interval=%s audit_session=%s\n", sem, work, audit);
        return 1;
    }
    puts("ipccheck ok permits=1 work_interval=retired audit_session=retired");
    return 0;
}
