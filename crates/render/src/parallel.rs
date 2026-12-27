//! Large pictures on several cores at once.

use std::sync::{Mutex, PoisonError};

/// Fewer pixels than this aren't worth another thread.
const PER_THREAD: usize = 1 << 16;
/// More hardly help, all of them wait for the same memory.
const THREADS: usize = 8;

/// Calls `f` for parts of this many each, with the number of the part, on several threads. Whoever is done takes the
/// next one: some cores are faster than others.
pub fn in_parts<T: Send>(
    data: &mut [T],
    part: usize,
    threads: usize,
    f: impl Fn(usize, &mut [T]) + Sync,
) {
    let parts = Mutex::new(data.chunks_mut(part.max(1)).enumerate());
    let work = || {
        loop {
            let next = parts.lock().unwrap_or_else(PoisonError::into_inner).next();
            let Some((i, part)) = next else { return };
            f(i, part);
        }
    };
    if threads <= 1 {
        return work();
    }
    std::thread::scope(|scope| {
        for _ in 1..threads {
            scope.spawn(work);
        }
        work();
    });
}

/// How many threads something is worth that takes as long as drawing so many pixels.
pub fn threads_for(pixels: usize) -> usize {
    if pixels <= PER_THREAD {
        // Asking how many there are takes longer than small pictures
        return 1;
    }
    std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(THREADS)
        .min(pixels.div_ceil(PER_THREAD))
}

/// Swaps rows and columns.
pub fn transpose<T: Copy + Send + Sync>(pixels: &[T], out: &mut [T], width: usize, threads: usize) {
    let height = pixels.len() / width.max(1);
    in_parts(out, height * 16, threads, |i, part| {
        // By rows of the source, which are next to each other in memory
        for (y, row) in pixels.chunks_exact(width.max(1)).enumerate() {
            let row = row.iter().skip(i * 16);
            for (pixel, column) in row.zip(part.chunks_mut(height)) {
                if let Some(out) = column.get_mut(y) {
                    *out = *pixel;
                }
            }
        }
    });
}
