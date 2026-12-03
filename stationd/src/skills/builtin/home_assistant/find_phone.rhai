// Rings the user's phone through the Home Assistant companion app: a
// critical notification, which sounds even when the phone is silenced.
// Held back until there is a phone to ring.
fn definition() {
    let phones = ha_phones();
    if phones == () {
        throw "список телефонов ещё не получен";
    }
    if phones.is_empty() {
        throw "в Home Assistant нет телефона с приложением (notify.mobile_app_*)";
    }
    let phone = #{ type: "string", enum: phones };
    #{ parameters: #{ type: "object", properties: #{ phone: phone }, required: [] } }
}

let phones = ha_phones() ?? [];
let asked = if type_of(args.phone) == "string" { args.phone } else { "" };
let phone = if asked == "" {
    if phones.len() != 1 {
        throw `several phones: ${phones.to_debug()}; ask the user which`;
    }
    phones[0]
} else {
    if !phones.contains(asked) {
        throw `no phone ${asked.to_debug()}; known: ${phones.to_debug()}`;
    }
    asked
};
// Android plays `alarm_stream` past silent mode; iOS needs a critical sound.
ha_notify(phone, #{
    title: "Найди телефон",
    message: "Колонка ищет этот телефон",
    data: #{
        ttl: 0,
        priority: "high",
        channel: "alarm_stream",
        push: #{ sound: #{ name: "default", critical: 1, volume: 1.0 } },
    },
});
#{ ringing: phone }
