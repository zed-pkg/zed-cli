use super::*;

#[test]
fn parallel_keeps_order_and_reports_errors() {
    let items: Vec<_> = (0..100).collect();
    let doubled = parallel(&items, |n| Ok(n * 2)).unwrap();
    assert_eq!(doubled, items.iter().map(|n| n * 2).collect::<Vec<_>>());
    let failed = parallel(&items, |n| {
        ensure!(*n != 50, "fifty");
        Ok(())
    });
    assert_eq!(failed.unwrap_err().to_string(), "fifty");
}
