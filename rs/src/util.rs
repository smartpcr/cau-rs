use std::thread;

/// Run a function on each item in parallel (one OS thread per item).
/// Closure must be Clone + Send + 'static. Results returned in input order.
pub fn parallel_map<T, R, F>(items: &[T], f: F) -> Vec<R>
where
    T: Clone + Send + 'static,
    R: Send + 'static,
    F: Fn(T) -> R + Send + Sync + Clone + 'static,
{
    let handles: Vec<_> = items
        .iter()
        .map(|item| {
            let item = item.clone();
            let f = f.clone();
            thread::spawn(move || f(item))
        })
        .collect();

    handles
        .into_iter()
        .map(|h| h.join().expect("Worker thread panicked"))
        .collect()
}
