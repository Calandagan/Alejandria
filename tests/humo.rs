#[test]
fn sqlite_trae_fts5() {
    let c = rusqlite::Connection::open_in_memory().unwrap();
    c.execute_batch("CREATE VIRTUAL TABLE t USING fts5(x, tokenize='unicode61 remove_diacritics 2'); INSERT INTO t VALUES('actualización del launcher');").unwrap();
    let n: i64 = c.query_row("SELECT count(*) FROM t WHERE t MATCH 'actualizacion'", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 1);
}
