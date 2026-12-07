//! This machine's network addresses.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Every address on a local interface that is up.
#[cfg(unix)]
pub fn interface_addrs() -> Vec<IpAddr> {
    let mut out = Vec::new();
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills `head` with a list we free below; each entry
    // and its address are valid until then.
    unsafe {
        if libc::getifaddrs(&mut head) != 0 {
            return out;
        }
        let mut cur = head;
        while !cur.is_null() {
            let ifa = &*cur;
            cur = ifa.ifa_next;
            if ifa.ifa_addr.is_null() || (ifa.ifa_flags & libc::IFF_UP as libc::c_uint) == 0 {
                continue;
            }
            match i32::from((*ifa.ifa_addr).sa_family) {
                libc::AF_INET => {
                    let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                    out.push(IpAddr::V4(Ipv4Addr::from(u32::from_be(
                        sin.sin_addr.s_addr,
                    ))));
                }
                libc::AF_INET6 => {
                    let sin6 = &*(ifa.ifa_addr as *const libc::sockaddr_in6);
                    out.push(IpAddr::V6(Ipv6Addr::from(sin6.sin6_addr.s6_addr)));
                }
                _ => {}
            }
        }
        libc::freeifaddrs(head);
    }
    out
}

/// Every address on a local interface that is up.
#[cfg(windows)]
pub fn interface_addrs() -> Vec<IpAddr> {
    use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
        GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows_sys::Win32::Networking::WinSock::{
        AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6,
    };

    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut len = 32 * 1024u32;
    let mut out = Vec::new();
    // The list can grow between asking for its size and asking for it.
    for _ in 0..4 {
        // u64s, so the buffer is aligned for the structs in it.
        let mut buf = vec![0u64; (len as usize).div_ceil(8)];
        let first = buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH;
        // SAFETY: `buf` holds at least `len` bytes.
        let err = unsafe {
            GetAdaptersAddresses(
                u32::from(AF_UNSPEC),
                flags,
                std::ptr::null(),
                first,
                &mut len,
            )
        };
        if err == ERROR_BUFFER_OVERFLOW {
            continue;
        }
        if err != ERROR_SUCCESS {
            break;
        }
        // SAFETY: on success `buf` holds a linked list of adapters, each
        // with a list of addresses, all inside `buf`.
        unsafe {
            let mut adapter: *const IP_ADAPTER_ADDRESSES_LH = first;
            while !adapter.is_null() {
                if (*adapter).OperStatus == IfOperStatusUp {
                    let mut unicast = (*adapter).FirstUnicastAddress;
                    while !unicast.is_null() {
                        let sa = (*unicast).Address.lpSockaddr;
                        match if sa.is_null() { 0 } else { (*sa).sa_family } {
                            AF_INET => {
                                let sin = &*(sa as *const SOCKADDR_IN);
                                out.push(IpAddr::V4(Ipv4Addr::from(u32::from_be(
                                    sin.sin_addr.S_un.S_addr,
                                ))));
                            }
                            AF_INET6 => {
                                let sin6 = &*(sa as *const SOCKADDR_IN6);
                                out.push(IpAddr::V6(Ipv6Addr::from(sin6.sin6_addr.u.Byte)));
                            }
                            _ => {}
                        }
                        unicast = (*unicast).Next;
                    }
                }
                adapter = (*adapter).Next;
            }
        }
        break;
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn loopback_is_up() {
        assert!(super::interface_addrs().iter().any(|a| a.is_loopback()));
    }
}
