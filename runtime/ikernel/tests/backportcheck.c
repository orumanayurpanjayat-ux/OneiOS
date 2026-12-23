// SPDX-License-Identifier: GPL-3.0-or-later
// Signed Darwin checks for "phone ikernel backportcheck". No persistent guest files.
#include <mach/mach.h>
#include <netinet/in.h>
#include <stdio.h>
#include <sys/event.h>
#include <sys/socket.h>
#include <unistd.h>

extern size_t os_proc_available_memory(void);
extern kern_return_t mach_vm_map(vm_map_t, mach_vm_address_t*, mach_vm_size_t, mach_vm_offset_t, int,
                                 mem_entry_name_port_t, memory_object_offset_t, boolean_t,
                                 vm_prot_t, vm_prot_t, vm_inherit_t);
extern kern_return_t mach_vm_deallocate(vm_map_t, mach_vm_address_t, mach_vm_size_t);

static int queues(void) {
    int q = kqueue();
    if (q < 0) return 0;
    int alias = dup(q);
    close(q);
    if (alias < 0) return 0;
    struct kevent change, event;
    struct timespec zero = {0};
    EV_SET(&change, 123, EVFILT_USER, EV_ADD | EV_CLEAR, NOTE_TRIGGER, 0, NULL);
    int ok = kevent(alias, &change, 1, NULL, 0, NULL) == 0 &&
             kevent(alias, NULL, 0, &event, 1, &zero) == 1 && event.ident == 123;
    close(alias);
    if (!ok) return 0;
    // Force reuse past the capacity of the kernel's queue table.
    for (int i = 0; i < 6000; ++i) {
        int fd = kqueue();
        if (fd < 0 || close(fd)) return 0;
    }
    return 1;
}

static int handoff(void) {
    semaphore_t s;
    mach_timespec_t poll = {0, 0};
    if (semaphore_create(mach_task_self(), &s, SYNC_POLICY_FIFO, 0)) return 0;
    int ok = semaphore_timedwait_signal(mach_task_self(), s, poll) != KERN_SUCCESS &&
             semaphore_timedwait(s, poll) == KERN_OPERATION_TIMED_OUT &&
             // A poll samples the old count before submitting its own signal.
             semaphore_timedwait_signal(s, s, poll) == KERN_OPERATION_TIMED_OUT &&
             semaphore_timedwait(s, poll) == KERN_SUCCESS &&
             semaphore_timedwait(s, poll) == KERN_OPERATION_TIMED_OUT;
    semaphore_destroy(mach_task_self(), s);
    return ok;
}

static int alignment(void) {
    mach_vm_address_t addr = 0;
    mach_vm_offset_t mask = (1ull << 33) - 1;
    // The shared cache can cover 8 GiB, the sole aligned point in the
    // default range. The heap range has a free 24 GiB address on V54.
    if (mach_vm_map(mach_task_self(), &addr, 16384, mask, VM_FLAGS_ANYWHERE | VM_MAKE_TAG(VM_MEMORY_MALLOC_SMALL), MACH_PORT_NULL, 0, FALSE,
                    VM_PROT_DEFAULT, VM_PROT_ALL, VM_INHERIT_DEFAULT)) return 0;
    int ok = !(addr & mask);
    return mach_vm_deallocate(mach_task_self(), addr, 16384) == 0 && ok;
}

static int memory(void) {
    task_vm_info_data_t vm = {0};
    mach_msg_type_number_t count = TASK_VM_INFO_COUNT;
    if (task_info(mach_task_self(), TASK_VM_INFO, (task_info_t)&vm, &count)) return 0;
    uint64_t avail = os_proc_available_memory(), rem = vm.limit_bytes_remaining;
    uint64_t delta = avail > rem ? avail - rem : rem - avail;
    return count >= TASK_VM_INFO_REV4_COUNT && vm.phys_footprint && avail && rem && delta <= (64ull << 20);
}

static int datagrams(void) {
    int fd = socket(AF_INET, SOCK_DGRAM, 0);
    if (fd < 0) return 0;
    struct sockaddr_in addr = {.sin_len = sizeof addr, .sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    socklen_t len = sizeof addr;
    int ok = !bind(fd, (struct sockaddr*)&addr, len) && !getsockname(fd, (struct sockaddr*)&addr, &len) &&
             !connect(fd, (struct sockaddr*)&addr, len);
    struct packet { struct msghdr hdr; size_t length; } batch[2] = {0};
    struct iovec v[] = {{ "x", 1 }, { "yz", 2 }};
    for (int i = 0; i < 2; ++i) {
        batch[i].hdr.msg_iov = &v[i];
        batch[i].hdr.msg_iovlen = 1;
    }
    char buf[2];
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
    ok = ok && syscall(481, fd, batch, 2, MSG_DONTWAIT) == 2 &&
         batch[0].length == 1 && batch[1].length == 2 &&
         recv(fd, buf, sizeof buf, MSG_DONTWAIT) == 1 && buf[0] == 'x' &&
         recv(fd, buf, sizeof buf, MSG_DONTWAIT) == 2 && buf[0] == 'y' && buf[1] == 'z';
#pragma clang diagnostic pop
    close(fd);
    return ok;
}

int main(void) {
    int sem = handoff(), vm = alignment(), mem = memory(), udp = datagrams(), kq = queues();
    int ok = sem && vm && mem && udp && kq;
    printf("backportcheck %s handoff=%d alignment=%d memory=%d udp=%d queues=%d\n",
           ok ? "ok" : "fail", sem, vm, mem, udp, kq);
    return !ok;
}
