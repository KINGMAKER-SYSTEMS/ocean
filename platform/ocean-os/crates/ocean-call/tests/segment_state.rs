use ocean_call::{
    SegmentAssembler, SegmentUpdate, Summarizer, SummaryAction, SummaryPolicy, TranscriptSegment,
};

#[test]
fn reset_allows_the_same_interim_again() {
    let mut assembler = SegmentAssembler::new();
    let interim = TranscriptSegment::interim("alice", "hello", 100);
    let expected = SegmentUpdate::Interim(interim.clone());

    assert_eq!(assembler.ingest(interim.clone()), expected);
    assert_eq!(assembler.ingest(interim.clone()), SegmentUpdate::Ignore);

    assembler.reset();
    assert_eq!(assembler.ingest(interim), expected);
}

#[test]
fn fresh_reset_is_harmless_and_whitespace_is_ignored() {
    let mut assembler = SegmentAssembler::new();
    assembler.reset();

    let blank = TranscriptSegment::interim("alice", " \t\n", 0);
    assert_eq!(assembler.ingest(blank), SegmentUpdate::Ignore);

    let interim = TranscriptSegment::interim("alice", "hello", 100);
    assert_eq!(
        assembler.ingest(interim.clone()),
        SegmentUpdate::Interim(interim)
    );
}

#[test]
fn silence_flushes_only_pending_finals() {
    let mut summarizer = Summarizer::new(SummaryPolicy {
        every_n_segments: 3,
        silence_ms: 1_000,
    });
    let first = TranscriptSegment::final_("alice", "hello", 100);
    let second = TranscriptSegment::final_("bob", "there", 500);
    let interim = TranscriptSegment::interim("bob", "again", 800);

    assert_eq!(summarizer.ingest_final(&first), SummaryAction::Wait);
    assert_eq!(summarizer.ingest_final(&second), SummaryAction::Wait);
    assert_eq!(summarizer.pending_count(), 2);
    assert_eq!(summarizer.ingest_final(&interim), SummaryAction::Wait);
    assert_eq!(summarizer.pending_count(), 2);

    assert_eq!(summarizer.on_tick(1_499), SummaryAction::Wait);
    assert_eq!(summarizer.pending_count(), 2);
    assert_eq!(
        summarizer.on_tick(1_501),
        SummaryAction::Summarize("hello there".into())
    );
    assert_eq!(summarizer.pending_count(), 0);
}
