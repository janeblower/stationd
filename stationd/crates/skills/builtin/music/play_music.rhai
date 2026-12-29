let track = resolve(args.query);
track.id = fresh_id();
start(track, 0);
#{ playing: track.title, artist: track.artist, duration_s: track.duration_s }
