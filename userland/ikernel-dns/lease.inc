// SPDX-License-Identifier: MIT
// Included after the pinned UDP helper's interface and PF_ROUTE reader.
// wifid resolves State:/Network/Service/<id>/IPv4 via the matching Setup
// Interface. The fallback service has no such record, even when IPMonitor
// elects it primary. Keep setup, user DNS and non-bridge state read-only.

#define SETUP_PREFIX "Setup:/Network/Service/"
#define STATE_PREFIX "State:/Network/Service/"
#define FALLBACK_ID "dev.idroid.en0"
#ifndef PROXY_KEY
#define PROXY_KEY "State:/Network/Global/Proxies"
#endif
#define OWNER CFSTR("OneiOSHostLease")
#define SETUP_PATTERN "^" SETUP_PREFIX "[^/]+/(Interface|IPv4|DNS)$"
#define STATE_PATTERN "^" STATE_PREFIX "([[:xdigit:]]{8}-[[:xdigit:]]{4}-[[:xdigit:]]{4}-[[:xdigit:]]{4}-[[:xdigit:]]{12}|dev[.]idroid[.]en0)/(IPv4|DNS)$"

struct DnsServers {
  size_t count;
  struct in_addr addrs[2];  // up to 2 host IPv4 resolvers + 127.0.0.1 fallback (BSD MAXNS = 3)
};

static CFArrayRef server_addresses(const struct DnsServers* dns) {
  CFStringRef items[3] = {NULL, NULL, NULL};
  CFIndex count = 0;
  char text[INET_ADDRSTRLEN];
  if (dns) {
    for (size_t i = 0; i < dns->count && i < 2; ++i) {
      if (inet_ntop(AF_INET, &dns->addrs[i], text, sizeof text)) {
        CFStringRef s = CFStringCreateWithCString(NULL, text, kCFStringEncodingUTF8);
        if (s) items[count++] = s;
      }
    }
  }
  CFStringRef lo = CFStringCreateWithCString(NULL, "127.0.0.1", kCFStringEncodingUTF8);
  if (lo) items[count++] = lo;
  CFArrayRef array = CFArrayCreate(NULL, (const void**)items, count, &kCFTypeArrayCallBacks);
  for (CFIndex i = 0; i < count; ++i) CFRelease(items[i]);
  return array;
}

static CFTypeRef property(CFTypeRef dict, CFStringRef key) {
  return dict && CFGetTypeID(dict) == CFDictionaryGetTypeID() ? CFDictionaryGetValue(dict, key) : NULL;
}

static CFStringRef service_key(CFStringRef domain, CFStringRef service, CFStringRef entity) {
  return CFStringCreateWithFormat(NULL, NULL, CFSTR("%@%@/%@"), domain, service, entity);
}

struct En0Setup {
  CFStringRef interface;
  int ambiguous;
};

static void find_en0(const void* key, const void* value, void* context) {
  if (!CFStringHasPrefix(key, CFSTR(SETUP_PREFIX)) || !CFStringHasSuffix(key, CFSTR("/Interface"))) return;
  CFTypeRef name = property(value, CFSTR("DeviceName"));
  if (!name || !CFEqual(name, CFSTR("en0"))) return;
  struct En0Setup* setup = context;
  if (setup->interface) setup->ambiguous = 1;
  setup->interface = key;
}

// The caller owns the returned service ID. A manual or ambiguous en0
// configuration belongs to iOS. Do not create a competing primary service.
static CFStringRef host_service(CFDictionaryRef snapshot, const struct Lease* lease, int* dns) {
  *dns = 1;
  if (!lease) return NULL;
  struct En0Setup setup = {0};
  if (!lease->cellular) CFDictionaryApplyFunction(snapshot, find_en0, &setup);
  if (!setup.interface) return CFRetain(CFSTR(FALLBACK_ID));
  if (setup.ambiguous) return NULL;

  const CFIndex start = sizeof(SETUP_PREFIX) - 1;
  CFIndex length = CFStringGetLength(setup.interface) - start - (sizeof("/Interface") - 1);
  if (length != 36) return NULL;
  CFStringRef id = CFStringCreateWithSubstring(NULL, setup.interface, CFRangeMake(start, length));
  char text[37];
  if (!CFStringGetCString(id, text, sizeof text, kCFStringEncodingASCII)) goto invalid;
  for (int i = 0; i < 36; ++i) {
    if (i == 8 || i == 13 || i == 18 || i == 23) {
      if (text[i] != '-') goto invalid;
    } else if (!text[i] || !strchr("0123456789abcdefABCDEF", text[i])) goto invalid;
  }
  CFStringRef ip_key = service_key(CFSTR(SETUP_PREFIX), id, CFSTR("IPv4"));
  CFTypeRef method = property(CFDictionaryGetValue(snapshot, ip_key), CFSTR("ConfigMethod"));
  CFRelease(ip_key);
  if (!method || !CFEqual(method, CFSTR("DHCP"))) goto invalid;
  CFStringRef dns_key = service_key(CFSTR(SETUP_PREFIX), id, CFSTR("DNS"));
  CFTypeRef manual = property(CFDictionaryGetValue(snapshot, dns_key), CFSTR("ServerAddresses"));
  if (manual && (CFGetTypeID(manual) != CFArrayGetTypeID() || CFArrayGetCount(manual))) *dns = 0;
  CFRelease(dns_key);
  return id;
invalid:
  CFRelease(id);
  return NULL;
}

static int bridge_value(CFStringRef key, CFTypeRef value) {
  // Pre-upgrade versions owned the two exact fallback keys without a marker.
  return CFEqual(key, CFSTR(SERVICE_KEY "IPv4")) || CFEqual(key, CFSTR(SERVICE_KEY "DNS")) ||
         property(value, OWNER) == kCFBooleanTrue;
}

struct LeaseChanges {
  CFMutableDictionaryRef set;
  CFMutableArrayRef remove;
};

// Called only on entries in SETUP_PATTERN or STATE_PATTERN. Remove stale
// bridge values even after a helper restart. Never remove a replacement.
static void reconcile(const void* key, const void* value, void* context) {
  struct LeaseChanges* changes = context;
  if (!CFStringHasPrefix(key, CFSTR(STATE_PREFIX))) return;
  CFTypeRef desired = CFDictionaryGetValue(changes->set, key);
  if (desired) {
    if (!bridge_value(key, value) || CFEqual(desired, value)) CFDictionaryRemoveValue(changes->set, key);
  } else if (bridge_value(key, value)) {
    CFArrayAppendValue(changes->remove, key);
  }
}

static void plan_lease(CFDictionaryRef snapshot, const struct Lease* lease, const struct DnsServers* dns_list,
                       struct LeaseChanges* changes) {
  int dns;
  CFStringRef id = host_service(snapshot, lease, &dns);
  if (id) {
    CFStringRef ip_key = service_key(CFSTR(STATE_PREFIX), id, CFSTR("IPv4"));
    CFStringRef dns_key = service_key(CFSTR(STATE_PREFIX), id, CFSTR("DNS"));
    CFTypeRef ip = CFDictionaryGetValue(snapshot, ip_key);
    if (!ip || bridge_value(ip_key, ip)) {
      CFArrayRef addresses = one_address(lease->addr), masks = one_address(lease->mask);
      CFArrayRef router = one_address(lease->router);
      const void* ip_keys[] = {OWNER, CFSTR("Addresses"), CFSTR("SubnetMasks"), CFSTR("InterfaceName"), CFSTR("Router")};
      const void* ip_values[] = {kCFBooleanTrue, addresses, masks,
          lease->cellular ? CFSTR("pdp_ip0") : CFSTR("en0"), CFArrayGetValueAtIndex(router, 0)};
      CFDictionaryRef ipv4 = dictionary(ip_keys, ip_values, lease->router.s_addr ? 5 : 4);
      CFDictionarySetValue(changes->set, ip_key, ipv4);
      CFRelease(router);
      CFRelease(masks);
      CFRelease(addresses);
      if (dns) {
        CFArrayRef servers = server_addresses(dns_list);
        const void* root = CFSTR("");
        CFArrayRef domains = CFArrayCreate(NULL, &root, 1, &kCFTypeArrayCallBacks);
        const void* keys[] = {OWNER, CFSTR("ServerAddresses"), CFSTR("SupplementalMatchDomains")};
        const void* values[] = {kCFBooleanTrue, servers, domains};
        CFDictionaryRef resolver = dictionary(keys, values, lease->router.s_addr ? 2 : 3);
        CFDictionarySetValue(changes->set, dns_key, resolver);
        // configd's separate DHCP client clears the configured service on
        // 'no server' even while the host lease is valid. wifid needs that
        // UUID, but IPMonitor can still use our private service during the
        // gap before refresh. Share the exact same routed lease and resolver.
        // Never offer an alternate path around a foreign DNS publisher.
        CFTypeRef existing = CFDictionaryGetValue(snapshot, dns_key);
        if (lease->router.s_addr && !CFEqual(id, CFSTR(FALLBACK_ID)) &&
            (!existing || bridge_value(dns_key, existing))) {
          CFDictionarySetValue(changes->set, CFSTR(SERVICE_KEY "IPv4"), ipv4);
          CFDictionarySetValue(changes->set, CFSTR(SERVICE_KEY "DNS"), resolver);
        }
        CFRelease(resolver);
        CFRelease(domains);
        CFRelease(servers);
      }
      CFRelease(ipv4);
    }
    CFRelease(dns_key);
    CFRelease(ip_key);
    CFRelease(id);
  }
  CFDictionaryApplyFunction(snapshot, reconcile, changes);
}

#if !defined(IDROID_DNS_MAC)

enum ProxyReadStatus {
  kProxyReadError = -1,
  kProxyReadDisabled = 0,
  kProxyReadEnabled = 1,
};

static int cf_truthy(CFDictionaryRef dict, CFStringRef key) {
  CFTypeRef value = CFDictionaryGetValue(dict, key);
  if (!value) return 0;
  if (CFGetTypeID(value) == CFBooleanGetTypeID()) return CFBooleanGetValue((CFBooleanRef)value) ? 1 : 0;
  if (CFGetTypeID(value) == CFNumberGetTypeID()) {
    int n = 0;
    return CFNumberGetValue((CFNumberRef)value, kCFNumberIntType, &n) && n != 0;
  }
  return 0;
}

static int proxy_enabled(CFDictionaryRef proxies) {
  if (!proxies || CFGetTypeID(proxies) != CFDictionaryGetTypeID()) return 0;
  return cf_truthy(proxies, CFSTR("HTTPEnable")) || cf_truthy(proxies, CFSTR("HTTPSEnable")) ||
         cf_truthy(proxies, CFSTR("SOCKSEnable")) || cf_truthy(proxies, CFSTR("ProxyAutoConfigEnable")) ||
         cf_truthy(proxies, CFSTR("ProxyAutoDiscoveryEnable"));
}

// The real en0 service in ServiceOrder. Settings writes proxy changes there;
// dev.idroid.en0 is only the synthetic service idroid-dns publishes. Skip missing
// or non-en0 services so a cellular/other service ahead of Wi-Fi cannot be chosen.
// An invalid service order is a read error. Only a valid search can disable the proxy.
static enum ProxyReadStatus preferences_proxies(CFDictionaryRef doc, CFDictionaryRef* out) {
  CFDictionaryRef services = CFDictionaryGetValue(doc, CFSTR("NetworkServices"));
  if (!services || CFGetTypeID(services) != CFDictionaryGetTypeID()) return kProxyReadError;
  CFStringRef cur_set = CFDictionaryGetValue(doc, CFSTR("CurrentSet"));
  if (!cur_set || CFGetTypeID(cur_set) != CFStringGetTypeID()) return kProxyReadError;
  CFStringRef prefix = CFSTR("/Sets/");
  CFIndex start = CFStringGetLength(prefix), length = CFStringGetLength(cur_set);
  if (!CFStringHasPrefix(cur_set, prefix) || start == length) return kProxyReadError;
  CFStringRef set_id = CFStringCreateWithSubstring(NULL, cur_set, CFRangeMake(start, length - start));
  if (!set_id) return kProxyReadError;
  CFDictionaryRef sets = CFDictionaryGetValue(doc, CFSTR("Sets"));
  CFDictionaryRef set = sets && CFGetTypeID(sets) == CFDictionaryGetTypeID()
                            ? CFDictionaryGetValue(sets, set_id) : NULL;
  CFRelease(set_id);
  if (!set || CFGetTypeID(set) != CFDictionaryGetTypeID()) return kProxyReadError;
  CFDictionaryRef network = CFDictionaryGetValue(set, CFSTR("Network"));
  CFDictionaryRef global = network && CFGetTypeID(network) == CFDictionaryGetTypeID()
                               ? CFDictionaryGetValue(network, CFSTR("Global")) : NULL;
  CFDictionaryRef ipv4 = global && CFGetTypeID(global) == CFDictionaryGetTypeID()
                             ? CFDictionaryGetValue(global, CFSTR("IPv4")) : NULL;
  CFArrayRef order = ipv4 && CFGetTypeID(ipv4) == CFDictionaryGetTypeID()
                         ? CFDictionaryGetValue(ipv4, CFSTR("ServiceOrder")) : NULL;
  if (!order || CFGetTypeID(order) != CFArrayGetTypeID()) return kProxyReadError;
  for (CFIndex i = 0; i < CFArrayGetCount(order); ++i) {
    CFStringRef id = CFArrayGetValueAtIndex(order, i);
    if (!id || CFGetTypeID(id) != CFStringGetTypeID()) return kProxyReadError;
    if (CFEqual(id, CFSTR(FALLBACK_ID))) continue;
    CFDictionaryRef service = CFDictionaryGetValue(services, id);
    if (!service) continue;
    if (CFGetTypeID(service) != CFDictionaryGetTypeID()) return kProxyReadError;
    CFDictionaryRef iface = CFDictionaryGetValue(service, CFSTR("Interface"));
    if (!iface) continue;
    if (CFGetTypeID(iface) != CFDictionaryGetTypeID()) return kProxyReadError;
    CFStringRef device = CFDictionaryGetValue(iface, CFSTR("DeviceName"));
    if (!device) continue;
    if (CFGetTypeID(device) != CFStringGetTypeID()) return kProxyReadError;
    if (!CFEqual(device, CFSTR("en0"))) continue;
    CFDictionaryRef proxies = CFDictionaryGetValue(service, CFSTR("Proxies"));
    if (proxies && CFGetTypeID(proxies) != CFDictionaryGetTypeID()) return kProxyReadError;
    if (!proxy_enabled(proxies)) return kProxyReadDisabled;
    *out = (CFDictionaryRef)CFRetain(proxies);
    return kProxyReadEnabled;
  }
  return kProxyReadDisabled;
}

// Reads the real en0 service's Proxies from a preferences.plist file. A disabled proxy
// dictionary (Settings leaves one with no HTTPEnable/HTTPSEnable) is kProxyReadDisabled.
// A failed open, parse or malformed preferences is kProxyReadError: the caller keeps the
// existing store value until a later refresh succeeds.
static enum ProxyReadStatus read_preferences_proxies_path(CFStringRef path, CFDictionaryRef* out) {
  *out = NULL;
  CFURLRef url = CFURLCreateWithFileSystemPath(NULL, path, kCFURLPOSIXPathStyle, false);
  if (!url) return kProxyReadError;
  CFReadStreamRef stream = CFReadStreamCreateWithFile(NULL, url);
  CFRelease(url);
  if (!stream) return kProxyReadError;
  if (!CFReadStreamOpen(stream)) {
    CFRelease(stream);
    return kProxyReadError;
  }
  CFPropertyListRef plist = CFPropertyListCreateWithStream(NULL, stream, 0, kCFPropertyListImmutable, NULL, NULL);
  CFReadStreamClose(stream);
  CFRelease(stream);
  if (!plist) return kProxyReadError;
  enum ProxyReadStatus status = CFGetTypeID(plist) == CFDictionaryGetTypeID()
                                    ? preferences_proxies((CFDictionaryRef)plist, out)
                                    : kProxyReadError;
  CFRelease(plist);
  return status;
}

// Builds State:/Network/Global/Proxies as CFNetwork expects it: the flat proxy dictionary
// plus __SCOPED__/en0 for the only network interface iDroid exposes.
static CFDictionaryRef global_proxy_dictionary(CFDictionaryRef proxies) {
  if (!proxies) return NULL;
  CFMutableDictionaryRef flat = CFDictionaryCreateMutableCopy(NULL, 0, proxies);
  if (!flat) return NULL;
  CFDictionaryRemoveValue(flat, CFSTR("__SCOPED__"));
  CFMutableDictionaryRef scoped = CFDictionaryCreateMutable(
      NULL, 0, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks);
  if (!scoped) {
    CFRelease(flat);
    return NULL;
  }
  CFDictionarySetValue(scoped, CFSTR("en0"), flat);
  CFMutableDictionaryRef global = CFDictionaryCreateMutableCopy(NULL, 0, flat);
  if (global) CFDictionarySetValue(global, CFSTR("__SCOPED__"), scoped);
  CFRelease(scoped);
  CFRelease(flat);
  return global;
}

#endif  // !defined(IDROID_DNS_MAC)

#ifndef ONEIOS_LEASE_TEST
extern CFDictionaryRef store_snapshot(SCDynamicStoreRef, CFArrayRef, CFArrayRef)
    __asm__("_SCDynamicStoreCopyMultiple");
extern Boolean store_watch(SCDynamicStoreRef, CFArrayRef, CFArrayRef)
    __asm__("_SCDynamicStoreSetNotificationKeys");
extern Boolean store_schedule(SCDynamicStoreRef, dispatch_queue_t)
    __asm__("_SCDynamicStoreSetDispatchQueue");
extern int necp_open(int flags) __asm__("_necp_open");
extern int necp_client_action(int necp_fd, uint32_t action, uint8_t* client_id,
                              size_t client_id_len, uint8_t* buffer, size_t buffer_size)
    __asm__("_necp_client_action");
extern uint32_t notify_post(const char* name);

static void read_host_dns4(struct DnsServers* out) {
  memset(out, 0, sizeof *out);
  uint32_t raw[4] = {0, 0, 0, 0};
  size_t len = sizeof raw;
  if (sysctlbyname("net.idroid.dns4", raw, &len, NULL, 0) != 0) return;
  size_t total = len / sizeof(uint32_t);
  for (size_t i = 0; i < total && out->count < 2; ++i) {
    uint32_t h = ntohl(raw[i]);
    if (h == 0 || (h >> 24) == 127) continue;
    out->addrs[out->count++].s_addr = raw[i];
  }
}

#if !defined(IDROID_DNS_MAC)
static enum ProxyReadStatus read_preferences_proxies(CFDictionaryRef* out) {
  return read_preferences_proxies_path(CFSTR("/private/var/preferences/SystemConfiguration/preferences.plist"), out);
}

static int publish_proxy(SCDynamicStoreRef store) {
  CFDictionaryRef proxies = NULL;
  enum ProxyReadStatus status = read_preferences_proxies(&proxies);
  if (status == kProxyReadError) {
    fprintf(stderr, "idroid-dns: cannot read proxy preferences; keeping existing proxy\n");
    return 0;
  }
  if (status == kProxyReadDisabled) {
    CFPropertyListRef existing = store_copy(store, CFSTR(PROXY_KEY));
    if (!existing) return 1;
    CFRelease(existing);
    const void* keys[] = {CFSTR(PROXY_KEY)};
    CFArrayRef gone = CFArrayCreate(NULL, keys, 1, &kCFTypeArrayCallBacks);
    Boolean done = store_set(store, NULL, gone, NULL);
    CFRelease(gone);
    if (done) notify_post("com.apple.system.config.proxy_change");
    if (!done) fprintf(stderr, "idroid-dns: cannot remove global proxies: %s\n", sc_error_string(sc_error()));
    return done;
  }
  CFDictionaryRef global = global_proxy_dictionary(proxies);
  CFRelease(proxies);
  if (!global) {
    fprintf(stderr, "idroid-dns: cannot build global proxy dictionary; keeping existing proxy\n");
    return 0;
  }
  CFPropertyListRef existing = store_copy(store, CFSTR(PROXY_KEY));
  if (existing && CFEqual(existing, global)) {
    CFRelease(existing);
    CFRelease(global);
    return 1;
  }
  if (existing) CFRelease(existing);
  const void* keys[] = {CFSTR(PROXY_KEY)};
  const void* values[] = {global};
  CFDictionaryRef dict = dictionary(keys, values, 1);
  Boolean done = store_set(store, dict, NULL, NULL);
  CFRelease(dict);
  CFRelease(global);
  if (done) notify_post("com.apple.system.config.proxy_change");
  if (!done) fprintf(stderr, "idroid-dns: cannot publish global proxies: %s\n", sc_error_string(sc_error()));
  return done;
}
#endif  // !defined(IDROID_DNS_MAC)

// A single serial queue owns the session, changes and recovery timer.
static SCDynamicStoreRef current_store;
static void refresh(SCDynamicStoreRef store, CFArrayRef keys, void* context) {
  (void)keys;
  (void)context;
  if (store != current_store) return;
#if !defined(IDROID_DNS_MAC)
  // Proxy publication is independent of IPv4/DNS publication. A rejected proxy write
  // must not prevent the resolver from being registered; the next tick retries it.
  (void)publish_proxy(store);
#endif
  struct Lease now;
  int up = read_lease(&now);
  if (up < 0) return;  // No snapshot. Preserve the last working lease.
  struct DnsServers dns;
  memset(&dns, 0, sizeof dns);
  if (up) read_host_dns4(&dns);
  const void* patterns[] = {CFSTR(SETUP_PATTERN), CFSTR(STATE_PATTERN)};
  CFArrayRef query = CFArrayCreate(NULL, patterns, 2, &kCFTypeArrayCallBacks);
  CFDictionaryRef snapshot = store_snapshot(store, NULL, query);
  CFRelease(query);
  if (snapshot) {
    struct LeaseChanges changes = {
      CFDictionaryCreateMutable(NULL, 0, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks),
      CFArrayCreateMutable(NULL, 0, &kCFTypeArrayCallBacks)
    };
    plan_lease(snapshot, up ? &now : NULL, &dns, &changes);
    CFRelease(snapshot);
    int dirty = CFDictionaryGetCount(changes.set) || CFArrayGetCount(changes.remove);
    int done = !dirty || store_set(store, changes.set, changes.remove, NULL);
    CFRelease(changes.remove);
    CFRelease(changes.set);
    if (done) return;
  }
  fprintf(stderr, "idroid-dns: lease store unavailable: %s\n", sc_error_string(sc_error()));
  current_store = NULL;
  store_schedule(store, NULL);
  CFRelease(store);
}

static void publish_service(void) {
  dispatch_queue_t queue = dispatch_queue_create("dev.idroid.dns.service", NULL);
  void (^sync_now)(void) = ^{
    if (!current_store) {
      current_store = store_create(NULL, CFSTR("dev.idroid.dns"), refresh, NULL);
      if (!current_store) return;
      // Do not subscribe to our own service writes. Keep the existing recovery
      // interval for lost notifications, configd restarts and route-only changes.
      const void* keys[] = {CFSTR("State:/Network/Interface/en0/IPv4"), CFSTR("State:/Network/Interface/en0/Link"),
          CFSTR("State:/Network/Interface/en0/IPConfigurationBusy"), CFSTR("State:/Network/Interface/pdp_ip0/IPv4")};
      const void* pattern = CFSTR(SETUP_PATTERN);
      CFArrayRef watch = CFArrayCreate(NULL, keys, 4, &kCFTypeArrayCallBacks);
      CFArrayRef setup = CFArrayCreate(NULL, &pattern, 1, &kCFTypeArrayCallBacks);
      if (store_watch(current_store, watch, setup)) store_schedule(current_store, queue);
      CFRelease(watch);
      CFRelease(setup);
    }
    refresh(current_store, NULL, NULL);
  };
  dispatch_source_t timer = dispatch_source_create(DISPATCH_SOURCE_TYPE_TIMER, 0, 0, queue);
  dispatch_source_set_event_handler(timer, sync_now);
  dispatch_source_set_timer(timer, DISPATCH_TIME_NOW, kRecheckSeconds * NSEC_PER_SEC, NSEC_PER_SEC);
  dispatch_resume(timer);

  // Also subscribe to NECP route/DNS notifications so network switches publish immediately.
  int necp_fd = necp_open(0);
  if (necp_fd >= 0) {
    static uint8_t client_id[16];
    uint8_t dummy = 0;
    if (necp_client_action(necp_fd, 1 /* ADD */, client_id, sizeof client_id, &dummy, 1) == 0) {
      dispatch_source_t necp_src =
          dispatch_source_create(DISPATCH_SOURCE_TYPE_READ, (uintptr_t)necp_fd, 0, queue);
      if (necp_src) {
        dispatch_source_set_event_handler(necp_src, ^{
          uint8_t buf[128];
          while (necp_client_action(necp_fd, 16 /* COPY_UPDATED_RESULT */, client_id,
                                    sizeof client_id, buf, sizeof buf) > 0) {
          }
          sync_now();
        });
        dispatch_resume(necp_src);
      } else {
        close(necp_fd);
      }
    } else {
      close(necp_fd);
    }
  }
}
#endif
