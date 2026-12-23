// SPDX-License-Identifier: MIT
// Exercise the production ioctl, rtnetlink and scratch-file transactions without
// a modem, privileges or any network access. Scratch files are real and private.
#include <assert.h>
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/fib_rules.h>
#include <net/if.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <unistd.h>

static int fake_socket(int family, int type, int protocol);
static int fake_ioctl(int fd, unsigned long op, struct ifreq *req);
static ssize_t fake_send(int fd, const void *data, size_t n);
static ssize_t fake_reply(int fd, void *reply, size_t n, struct sockaddr *peer);
#define socket fake_socket
#define ioctl fake_ioctl
#define sendto(fd, data, n, flags, dest, len) ((void)(dest), fake_send(fd, data, n))
#define recvfrom(fd, data, n, flags, peer, len) fake_reply(fd, data, n, peer)
#define poll(fds, n, ms) ((void)(fds), 1)
#include "../baseband/pdn_net.c"
#undef socket
#undef ioctl
#undef sendto
#undef recvfrom
#undef poll

static struct {
    int index, flags, mtu;
    uint32_t ip, mask;
    bool route, rule, rule_oif, race_address;
    unsigned adds, deletes, changes;
    unsigned fail;
    struct nlmsghdr sent;
    int err;
} sim;

static int fake_socket(int family, int type, int protocol) {
    assert(type & SOCK_CLOEXEC);
    assert((family == AF_INET && !protocol) || (family == AF_NETLINK && protocol == NETLINK_ROUTE));
    return open("/dev/null", O_RDONLY);
}

static int fake_ioctl(int fd, unsigned long op, struct ifreq *req) {
    assert(fd >= 0 && !strcmp(req->ifr_name, PDN_NETDEV));
    if (sim.fail == op) { errno = EIO; return -1; }
    switch (op) {
    case SIOCGIFINDEX: req->ifr_ifindex = sim.index; break;
    case SIOCGIFFLAGS: req->ifr_flags = sim.flags; break;
    case SIOCGIFMTU: req->ifr_mtu = sim.mtu; break;
    case SIOCGIFADDR:
    case SIOCGIFNETMASK:
        if (!sim.ip) { errno = EADDRNOTAVAIL; return -1; }
        ((struct sockaddr_in *)&req->ifr_addr)->sin_addr.s_addr = op == SIOCGIFADDR ? sim.ip : sim.mask;
        break;
    case SIOCSIFFLAGS: sim.flags = req->ifr_flags; sim.changes++; break;
    case SIOCSIFMTU: sim.mtu = req->ifr_mtu; sim.changes++; break;
    default: assert(0 && "unexpected link mutation");
    }
    return 0;
}

static uint32_t attr(const struct rtattr *a, int type) {
    assert(a->rta_type == type && a->rta_len == RTA_LENGTH(4));
    uint32_t value;
    memcpy(&value, RTA_DATA(a), sizeof value);
    return value;
}

static ssize_t fake_send(int fd, const void *data, size_t n) {
    const struct nlmsghdr *h = data;
    assert(fd >= 0 && n == h->nlmsg_len && h->nlmsg_pid == 0);
    unsigned op = h->nlmsg_type;
    bool add = op == RTM_NEWADDR || op == RTM_NEWROUTE || op == RTM_NEWRULE;
    assert(h->nlmsg_flags == (NLM_F_REQUEST | NLM_F_ACK | (add ? NLM_F_CREATE | NLM_F_EXCL : 0)));
    sim.sent = *h;
    sim.err = 0;
    if (sim.fail == op) { sim.err = EIO; return n; }
    switch (op) {
    case RTM_NEWADDR:
    case RTM_DELADDR: {
        struct ifaddrmsg *a = NLMSG_DATA(h);
        assert(a->ifa_index == (unsigned)sim.index && a->ifa_family == AF_INET && a->ifa_prefixlen == 30);
        struct rtattr *local = IFA_RTA(a);
        uint32_t ip = attr(local, IFA_LOCAL);
        assert(ip == inet_addr("192.0.2.2"));
        assert(attr((struct rtattr *)((char *)local + RTA_SPACE(4)), IFA_FLAGS) == IFA_F_NOPREFIXROUTE);
        if (add && sim.race_address) {
            sim.ip = ip;
            sim.mask = inet_addr("255.255.255.252");
        }
        if (add && sim.ip) { sim.err = EEXIST; break; }
        if (!add && ip != sim.ip) { sim.err = EADDRNOTAVAIL; break; }
        sim.ip = add ? ip : 0;
        sim.mask = add ? inet_addr("255.255.255.252") : 0;
        break;
    }
    case RTM_NEWROUTE:
    case RTM_DELROUTE: {
        struct rtmsg *r = NLMSG_DATA(h);
        assert(r->rtm_family == AF_INET && r->rtm_table == RT_TABLE_MAIN && r->rtm_dst_len == 0);
        assert(attr(RTM_RTA(r), RTA_OIF) == (unsigned)sim.index);
        if (add && sim.route) { sim.err = EEXIST; break; }
        sim.route = add;
        break;
    }
    case RTM_NEWRULE:
    case RTM_DELRULE: {
        struct fib_rule_hdr *r = NLMSG_DATA(h);
        assert(r->family == AF_INET && r->table == RT_TABLE_MAIN && r->action == FR_ACT_TO_TBL);
        assert(attr((struct rtattr *)(r + 1), FRA_PRIORITY) == PDN_RULE_PREF);
        // An optional output interface selector follows the protocol.
        size_t base = NLMSG_LENGTH(sizeof *r) + RTA_SPACE(4) + RTA_SPACE(1);
        bool oif = h->nlmsg_len > base;
        if (oif) {
            const struct rtattr *a = (const void *)((const char *)h + base);
            assert(a->rta_type == FRA_OIFNAME && h->nlmsg_len == base + RTA_ALIGN(a->rta_len));
            assert(!strcmp(RTA_DATA(a), PDN_NETDEV));
        }
        if (!add) assert(oif == sim.rule_oif);
        if (add && sim.rule) { sim.err = EEXIST; break; }
        sim.rule = add;
        sim.rule_oif = add && oif;
        break;
    }
    default: assert(0 && "unexpected netlink request");
    }
    if (add) sim.adds++; else sim.deletes++;
    return n;
}

static ssize_t fake_reply(int fd, void *reply, size_t n, struct sockaddr *peer) {
    struct nlmsghdr *h = reply;
    assert(fd >= 0 && n >= NLMSG_LENGTH(sizeof(struct nlmsgerr)));
    ((struct sockaddr_nl *)peer)->nl_pid = 0;
    *h = (struct nlmsghdr){ .nlmsg_len = n, .nlmsg_type = NLMSG_ERROR, .nlmsg_seq = sim.sent.nlmsg_seq };
    struct nlmsgerr *err = NLMSG_DATA(h);
    *err = (struct nlmsgerr){ .error = -sim.err, .msg = sim.sent };
    return n;
}

static const qmi_wds_settings cell = {
    .have_ipv4 = true, .ipv4 = "192.0.2.2", .mask = "255.255.255.252", .gateway = "192.0.2.1",
    .mtu = 1400, .dns1 = "192.0.2.53",
};

static void reset(void) {
    memset(&sim, 0, sizeof sim);
    sim.index = 47;
    sim.flags = IFF_POINTOPOINT;
    sim.mtu = 1500;
}

static void replace(const char *path, const char *text) {
    FILE *f = fopen("staged", "w");
    assert(f && fputs(text, f) >= 0 && !fclose(f) && !rename("staged", path));
}

static void contains(const char *path, const char *text) {
    char buf[512] = {0};
    FILE *f = fopen(path, "r");
    assert(f && fread(buf, 1, sizeof buf - 1, f) > 0 && !fclose(f));
    assert(strstr(buf, text));
}

static void existing_network(void) {
    struct br_pdn_net net = {0};
    for (unsigned flags = 0; flags < 4; flags++) {
        reset();
        sim.route = flags & 1;
        sim.rule = flags & 2;
        sim.flags |= IFF_UP;
        sim.ip = inet_addr(cell.ipv4);
        sim.mask = inet_addr(cell.mask);
        assert(!br_pdn_net_apply(&net, &cell, "."));
        assert(sim.route && sim.rule);
        assert(br_pdn_net_apply(&net, &cell, ".") == -1 && errno == EALREADY);
        br_pdn_net_restore(&net);
        br_pdn_net_restore(&net);
        assert(sim.changes == 0 && sim.mtu == 1500 && (sim.flags & IFF_UP));
        assert(sim.ip == inet_addr(cell.ipv4) && sim.mask == inet_addr(cell.mask));
        assert(sim.route == !!(flags & 1) && sim.rule == !!(flags & 2));
        assert(sim.deletes == 2u - __builtin_popcount(flags));
        assert(access("uplink.state", F_OK) && access("resolv.conf", F_OK));
    }
    sim.ip = inet_addr("198.51.100.1");
    assert(br_pdn_net_apply(&net, &cell, ".") == -1 && errno == EADDRINUSE);
    assert(sim.ip == inet_addr("198.51.100.1") && !sim.changes);
    sim.ip = inet_addr(cell.ipv4);
    sim.mask = inet_addr("255.255.255.0");
    assert(br_pdn_net_apply(&net, &cell, ".") == -1 && errno == EADDRINUSE);
    assert(sim.mask == inet_addr("255.255.255.0") && !sim.changes);
    reset();
    sim.race_address = true;
    assert(br_pdn_net_apply(&net, &cell, ".") == -1 && errno == EADDRINUSE);
    assert(sim.ip == inet_addr(cell.ipv4) && !sim.changes && !sim.deletes);
}

static void rollback(void) {
    struct br_pdn_net net = {0};
    const unsigned failures[] = {SIOCGIFMTU, RTM_NEWADDR, SIOCSIFMTU, SIOCSIFFLAGS, RTM_NEWROUTE, RTM_NEWRULE};
    for (unsigned i = 0; i < sizeof failures / sizeof *failures; i++) {
        reset();
        sim.fail = failures[i];
        assert(br_pdn_net_apply(&net, &cell, ".") == -1);
        assert(!net.state && !sim.route && !sim.rule && !sim.ip && !sim.mask);
        assert(sim.mtu == 1500 && sim.flags == IFF_POINTOPOINT && sim.adds == sim.deletes);
    }
    reset();
    // Failed resolver publication after successful uplink write and network setup.
    replace("uplink.state", "keep=1\n");
    assert(!symlink("uplink.state", "resolv.conf"));
    assert(br_pdn_net_apply(&net, &cell, ".") == -1);
    assert(!sim.route && !sim.rule && !sim.ip && sim.adds == sim.deletes);
    assert(!(sim.flags & IFF_UP) && sim.mtu == 1500);
    contains("uplink.state", "keep=1\n");
    assert(!unlink("resolv.conf") && !unlink("uplink.state"));
}

static void restore_files(void) {
    reset();
    struct br_pdn_net net = {0};
    replace("uplink.state", "keep=1\ncell_ip=198.51.100.1\n");
    replace("resolv.conf", "nameserver 198.51.100.53\n");
    assert(!br_pdn_net_apply(&net, &cell, "."));
    contains("uplink.state", "keep=1\n");
    contains("uplink.state", "cell_ip=192.0.2.2\n");
    contains("resolv.conf", "nameserver 192.0.2.53\n");
    assert(sim.ip == inet_addr(cell.ipv4) && sim.mtu == 1400 && (sim.flags & IFF_UP));
    sim.flags |= IFF_MULTICAST;
    br_pdn_net_restore(&net);
    contains("uplink.state", "keep=1\ncell_ip=198.51.100.1\n");
    contains("resolv.conf", "nameserver 198.51.100.53\n");
    assert(sim.flags == (IFF_POINTOPOINT | IFF_MULTICAST) && !sim.ip && sim.mtu == 1500);
    assert(!br_pdn_net_apply(&net, &cell, "."));
    replace("uplink.state", "primary=wlan0\n");
    replace("resolv.conf", "nameserver 203.0.113.53\n");
    br_pdn_net_restore(&net);
    contains("uplink.state", "primary=wlan0\n");
    contains("resolv.conf", "nameserver 203.0.113.53\n");
    assert(!br_pdn_net_apply(&net, &cell, "."));
    contains("uplink.state", "primary=wlan0\n");
    contains("resolv.conf", "nameserver 203.0.113.53\n");
    br_pdn_net_restore(&net);
    assert(!unlink("uplink.state") && !unlink("resolv.conf"));
}

static void wifi_primary_rule(void) {
    struct br_pdn_net net = {0};
    const char *states[] = {"primary=wlan0\n", "keep=1\nprimary=rmnet_data0\n", "keep=1\n"};
    for (unsigned i = 0; i < 3; i++) {
        reset();
        replace("uplink.state", states[i]);
        assert(!br_pdn_net_apply(&net, &cell, "."));
        // Only a Wi-Fi primary limits the rule to the PDN interface.
        assert(sim.rule && sim.route && sim.rule_oif == (i == 0));
        br_pdn_net_restore(&net);
        assert(!sim.rule && !sim.route && sim.adds == sim.deletes);
        contains("uplink.state", states[i]);
        assert(!unlink("uplink.state"));
    }
    reset();
    assert(!br_pdn_net_apply(&net, &cell, "."));
    assert(sim.rule && !sim.rule_oif);
    br_pdn_net_restore(&net);
    assert(!sim.rule);
}

static void replace_link(void) {
    reset();
    struct br_pdn_net net = {0};
    assert(!br_pdn_net_apply(&net, &cell, "."));
    sim.index++;
    sim.ip = inet_addr("198.51.100.1");
    br_pdn_net_restore(&net);
    assert(!sim.rule && sim.deletes == 1 && sim.ip == inet_addr("198.51.100.1"));
    assert(sim.mtu == 1400 && (sim.flags & IFF_UP));
    reset();
    assert(!br_pdn_net_apply(&net, &cell, "."));
    sim.mtu = 1350;
    br_pdn_net_restore(&net);
    assert(sim.mtu == 1350 && !sim.rule && !sim.route && !sim.ip);
    reset();
    assert(!br_pdn_net_apply(&net, &cell, "."));
    sim.ip = inet_addr("198.51.100.3");
    br_pdn_net_restore(&net);
    assert(sim.ip == inet_addr("198.51.100.3") && !sim.rule && !sim.route);
    assert(sim.deletes == 2 && sim.flags & IFF_UP);
}

static void guest_link(void) {
    reset();
    struct br_pdn_net net = {0};
    assert(!br_pdn_net_guest_up(&net));
    assert(!sim.adds && sim.changes == 1 && (sim.flags & IFF_UP));
    br_pdn_net_restore(&net);
    assert(!sim.deletes && sim.changes == 2 && !(sim.flags & IFF_UP));
    reset();
    sim.flags |= IFF_UP;
    assert(!br_pdn_net_guest_up(&net));
    br_pdn_net_restore(&net);
    assert(!sim.changes && sim.flags & IFF_UP);
    reset();
    sim.ip = inet_addr("198.51.100.1");
    assert(br_pdn_net_guest_up(&net) == -1 && errno == EADDRINUSE);
    assert(!sim.changes && !(sim.flags & IFF_UP));
}

int main(void) {
    char dir[] = "/tmp/oneios-pdn.XXXXXX";
    assert(mkdtemp(dir) && !chdir(dir));
    existing_network();
    rollback();
    restore_files();
    wifi_primary_rule();
    replace_link();
    guest_link();
    assert(!chdir("/") && !rmdir(dir));
    puts("PDN network ownership tests passed");
    return 0;
}
