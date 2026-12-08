use atomcode_capabilities::session::SessionManager;
use std::path::PathBuf;
fn main() {
    let mut args = std::env::args_os().skip(1);
    let bucket = PathBuf::from(args.next().unwrap());
    let version: u32 = args.next().unwrap().into_string().unwrap().parse().unwrap();
    assert_eq!(atomcode_kernel::session::SESSION_FORMAT_VERSION, version);
    let m = SessionManager::with_root(bucket.clone());
    let list = SessionManager::scan_catalog(bucket.parent().unwrap());
    for (id, newer) in [("plain", false), ("extended", true)] {
        assert_eq!(
            list.entries
                .iter()
                .find(|e| e.id == id)
                .unwrap()
                .needs_newer_version,
            newer
        );
        let l = m.acquire_lease(id).unwrap();
        let res = m.open_for_resume(&l);
        if newer {
            assert!(matches!(
                res,
                Err(
                    atomcode_capabilities::session::SessionStoreError::FutureSchema {
                        found: 17,
                        supported,
                        ..
                    }
                ) if supported == version
            ));
        } else {
            use atomcode_kernel::message::Role;
            let (loaded, pending) = res.unwrap();
            assert!(pending.is_none());
            let messages = loaded.snapshot.messages;
            assert_eq!(messages.len(), 2);
            assert_eq!(messages[0].role, Role::User);
            assert_eq!(messages[0].text, "hello");
            assert_eq!(messages[1].role, Role::Assistant);
            assert_eq!(messages[1].text, "hi there");
        }
        println!("{id}: newer={newer}");
    }
}
