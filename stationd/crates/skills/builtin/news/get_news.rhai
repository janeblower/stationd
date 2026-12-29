fn definition() {
    if settings().feeds.is_empty() {
        throw "в настройках нет лент";
    }
    #{}
}

// Headlines change every few minutes, but a follow-up question should not
// cost another round of downloads.
let cached = store_get("news");
if cached != () && now().unix - cached.at < 300 {
    return cached.news;
}
let got = rss("rss", settings().feeds);
if got.feeds.is_empty() {
    let why = "";
    for failure in got.failures {
        why += if why == "" { failure } else { "; " + failure };
    }
    throw `no feed answered: ${why}`;
}
let news = #{ feeds: got.feeds };
store_set("news", #{ at: now().unix, news: news });
news
