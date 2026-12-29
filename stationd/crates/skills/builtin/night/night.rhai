let s = settings();
let time = now().time.sub_string(0, 5);
let night = if s.start <= s.end {
    time >= s.start && time < s.end
} else {
    time >= s.start || time < s.end
};
if night {
    volume_cap(s.max_level);
    speech_mode(s.tts_percent, s.whisper);
} else {
    volume_cap(());
    speech_mode(100, false);
}
