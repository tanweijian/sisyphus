//! Persistence dispatch policy must agree with the transport compatibility window.
use sisyphus_persistence::agents::AgentVersion;
use sisyphus_proto::{agent::Version, version};

#[test]
fn persisted_versions_preserve_the_protocol_release_window() {
    let current = AgentVersion::server();
    assert_eq!(
        (current.major, current.minor, current.patch),
        (
            version::VERSION.major,
            version::VERSION.minor,
            version::VERSION.patch
        )
    );
    for server in [
        Version {
            major: 0,
            minor: 1,
            patch: 0,
        },
        Version {
            major: 1,
            minor: 0,
            patch: 2,
        },
        Version {
            major: 1,
            minor: 10,
            patch: 1,
        },
    ] {
        let stored_server = AgentVersion {
            major: server.major,
            minor: server.minor,
            patch: server.patch,
        };
        for major in 0..=2 {
            for minor in [0, 1, 8, 9, 10, 11] {
                for patch in [0, 1, 2] {
                    let peer = Version {
                        major,
                        minor,
                        patch,
                    };
                    let stored_peer = AgentVersion {
                        major,
                        minor,
                        patch,
                    };
                    assert_eq!(
                        stored_peer.too_old(&stored_server),
                        version::peer_too_old(&peer, &server)
                    );
                    assert_eq!(
                        stored_peer.too_new(&stored_server),
                        version::peer_too_new(&peer, &server)
                    );
                    assert_eq!(
                        stored_peer.in_window(&stored_server),
                        version::peer_in_window(&peer, &server)
                    );
                }
            }
        }
    }
}
