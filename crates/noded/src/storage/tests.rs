use super::*;

fn polled<T>(asked: &mut std::pin::Pin<Box<impl std::future::Future<Output = T>>>) -> bool {
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    std::future::Future::poll(asked.as_mut(), &mut cx).is_pending()
}

#[tokio::test]
async fn a_count_runs_once_the_count_asked_before_it_has_answered() {
    let (counting, counts) = Counting::new();
    let task = tokio::spawn(super::counting(counts));
    let (order, ordered) = std::sync::mpsc::channel();
    let (began, first_began) = oneshot::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let first_order = order.clone();
    let mut first = Box::pin(counting.count(move || {
        first_order.send("first begins").unwrap();
        began.send(()).unwrap();
        released.recv().unwrap();
        first_order.send("first ends").unwrap();
        Ok(1)
    }));
    let mut second = Box::pin(counting.count(move || {
        order.send("second begins").unwrap();
        Ok(2)
    }));
    assert!(polled(&mut first));
    assert!(polled(&mut second));
    first_began.await.unwrap();
    release.send(()).unwrap();
    let (first, second) = tokio::join!(first, second);
    assert_eq!((first.unwrap(), second.unwrap()), (1, 2));
    assert_eq!(
        ordered.try_iter().collect::<Vec<_>>(),
        ["first begins", "first ends", "second begins"]
    );
    drop(counting);
    task.await.unwrap();
}

#[tokio::test]
async fn a_count_whose_asker_has_gone_never_runs() {
    let (counting, counts) = Counting::new();
    let ran = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut asked = Box::pin(counting.count({
        let ran = ran.clone();
        move || {
            ran.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
    }));
    assert!(polled(&mut asked));
    drop(asked);
    drop(counting);
    super::counting(counts).await;
    assert!(!ran.load(std::sync::atomic::Ordering::SeqCst));
}

#[tokio::test]
async fn a_count_asked_once_the_counting_task_has_ended_says_the_node_stopped() {
    let (counting, counts) = Counting::new();
    drop(counts);
    let asked = counting.count(|| Ok(())).await;
    assert!(matches!(asked, Err(Error::Stopped)));
}

#[test]
fn allocated_sums_a_tree_and_a_missing_path_is_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let nested = dir.path().join("a").join("b");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(nested.join("file"), vec![7u8; 20_000]).unwrap();
    std::fs::write(dir.path().join("top"), vec![1u8; 9_000]).unwrap();
    let file = allocated(&nested.join("file")).unwrap().unwrap();
    let tree = allocated(dir.path()).unwrap().unwrap();
    assert!(tree >= file + allocated(&dir.path().join("top")).unwrap().unwrap());
    assert_eq!(allocated(&dir.path().join("missing")).unwrap(), None);
}

#[cfg(unix)]
#[test]
fn allocated_counts_blocks_on_disk_not_a_sparse_length() {
    let dir = tempfile::tempdir().unwrap();
    let sparse = dir.path().join("sparse");
    let file = std::fs::File::create(&sparse).unwrap();
    file.set_len(64 << 20).unwrap();
    assert!(allocated(&sparse).unwrap().unwrap() < 64 << 20);
    let written = dir.path().join("written");
    std::fs::write(&written, vec![3u8; 64 << 10]).unwrap();
    assert!(allocated(&written).unwrap().unwrap() >= 64 << 10);
}

#[test]
fn workspace_lists_only_the_stores_own_directories_with_their_bytes() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(host::BLOBS_DIR)).unwrap();
    std::fs::create_dir(dir.path().join("runtime")).unwrap();
    std::fs::create_dir(dir.path().join(host::STATE_DIR)).unwrap();
    std::fs::write(dir.path().join("state").join("rows"), vec![1u8; 4096]).unwrap();
    std::fs::write(dir.path().join("anchor"), b"a").unwrap();
    std::fs::write(dir.path().join(".bash_history"), b"ls").unwrap();
    std::fs::create_dir(dir.path().join("operator")).unwrap();
    let entries = workspace(dir.path()).unwrap();
    let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
    assert_eq!(names, [host::BLOBS_DIR, "runtime", host::STATE_DIR]);
    assert_eq!(
        entries[2].allocated_bytes,
        allocated(&dir.path().join("state")).unwrap()
    );
}

#[cfg(unix)]
#[test]
fn disk_answers_the_filesystem_holding_the_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let disk = disk(dir.path()).unwrap().unwrap();
    assert!(disk.total_bytes > 0);
    assert!(disk.free_bytes <= disk.total_bytes);
    assert!(disk.available_bytes <= disk.free_bytes);
}

#[test]
fn blob_log_carries_every_usage_field_in_wire_order() {
    let usage = blob::Usage {
        segments: 1,
        segment_bytes: 2,
        live_bytes: 3,
        dead_bytes: 4,
        records: 5,
        framed_files: 6,
        framed_bytes: 7,
    };
    let expected: Vec<u8> = (1u64..=7).flat_map(u64::to_le_bytes).collect();
    assert_eq!(abi::encode(&super::blob_log(usage)), expected);
}
