let from = args.from.to_upper();
let to = (args.to ?? settings().home).to_upper();
let amount = args.amount ?? 1.0;

let r = http("exchange_rates", "GET", "/v6/latest/" + url_encode(from), #{}, ());
if r.status != 200 { throw `сервис курсов ответил ${r.status}`; }
if r.body.result != "success" { throw `нет валюты ${from}`; }
let rate = r.body.rates[to];
if rate == () { throw `нет валюты ${to}`; }

#{ from: from, to: to, amount: amount, result: amount * rate, date: r.body.time_last_update_utc }
