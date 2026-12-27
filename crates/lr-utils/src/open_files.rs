//! How many files and connections this process may have open.

/// Enough for a server's connections. macOS refuses more than 10240.
#[cfg(unix)]
const WANTED: libc::rlim_t = 8192;

/// Raise the soft limit on open files to [`WANTED`], or as near as the hard
/// limit allows. Programs that macOS starts from the desktop get 256, which
/// the connections of a few clients use up. Never lowers it.
#[cfg(unix)]
pub fn raise_limit() {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `limit` is a valid rlimit for the duration of both calls.
    let result = unsafe {
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) != 0 {
            Err(std::io::Error::last_os_error())
        } else {
            let wanted = WANTED.min(limit.rlim_max);
            if limit.rlim_cur >= wanted {
                return;
            }
            limit.rlim_cur = wanted;
            if libc::setrlimit(libc::RLIMIT_NOFILE, &limit) != 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        }
    };
    if let Err(error) = result {
        tracing::warn!("Could not raise the limit on open files: {error}");
    }
}

/// Windows has no such limit on sockets.
#[cfg(not(unix))]
pub fn raise_limit() {}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn soft_limit() -> libc::rlim_t {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: `limit` is a valid rlimit.
        assert_eq!(
            unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) },
            0
        );
        limit.rlim_cur
    }

    fn set_soft_limit(soft: libc::rlim_t) {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: `limit` is a valid rlimit. The hard limit stays.
        unsafe {
            assert_eq!(libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit), 0);
            limit.rlim_cur = soft.min(limit.rlim_max);
            assert_eq!(libc::setrlimit(libc::RLIMIT_NOFILE, &limit), 0);
        }
    }

    #[test]
    fn a_low_limit_is_raised_and_a_high_one_kept() {
        // Not as low as 256: the other tests of this process need theirs.
        set_soft_limit(1024);
        raise_limit();
        let raised = soft_limit();
        assert!(raised > 1024, "{raised}");
        set_soft_limit(10_000);
        let high = soft_limit();
        raise_limit();
        assert_eq!(soft_limit(), high);
    }
}
