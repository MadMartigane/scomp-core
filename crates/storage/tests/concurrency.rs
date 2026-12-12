use std::thread;

use scomp_storage::{GLOBAL_SECTOR, Store};

const THREADS_PER_HANDLE: usize = 4;
const UNIQUE_KEYS_PER_THREAD: usize = 50;
const SHARED_UPSERTS_PER_THREAD: usize = 50;
const SHARED_KEY: &str = "shared";

#[test]
fn concurrent_writes_from_two_handles() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("scomp.db");
    let handles = [Store::open(&path)?, Store::open(&path)?];

    let workers: Vec<_> = (0..THREADS_PER_HANDLE * handles.len())
        .map(|thread_index| {
            let store = handles[thread_index % handles.len()].clone();
            thread::spawn(move || -> Result<(), scomp_storage::StoreError> {
                for key_index in 0..UNIQUE_KEYS_PER_THREAD {
                    let key = format!("t{thread_index}-k{key_index}");
                    store.memory_set(GLOBAL_SECTOR, &key, "value")?;
                }
                for upsert in 0..SHARED_UPSERTS_PER_THREAD {
                    store.memory_set(
                        GLOBAL_SECTOR,
                        SHARED_KEY,
                        &format!("{thread_index}-{upsert}"),
                    )?;
                }
                Ok(())
            })
        })
        .collect();

    for worker in workers {
        worker.join().map_err(|_| "writer thread panicked")??;
    }

    let expected = THREADS_PER_HANDLE * handles.len() * UNIQUE_KEYS_PER_THREAD + 1;
    assert_eq!(handles[0].memory_list(GLOBAL_SECTOR, None)?.len(), expected);
    assert!(handles[1].memory_get(GLOBAL_SECTOR, SHARED_KEY)?.is_some());
    Ok(())
}
