// The resolver checks the token before the query, so a request without one
// answers 400 only to a valid token.
let answer = http("yt_resolver", "GET", "/resolve", #{}, ());
if answer.status == 401 || answer.status == 403 {
    throw `HTTP ${answer.status}: the token was refused`;
}
