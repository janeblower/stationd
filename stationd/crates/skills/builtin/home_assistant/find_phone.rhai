fn definition() {
    let phones = phones();
    if phones.is_empty() {
        throw "в Home Assistant нет телефона с приложением (notify.mobile_app_*)";
    }
    let phone = #{ type: "string", enum: phones };
    #{ parameters: #{ type: "object", properties: #{ phone: phone } } }
}

let phones = phones();
let phone = args.phone;
if phone == () {
    if phones.len() != 1 {
        throw `several phones: ${phones.to_debug()}; ask the user which`;
    }
    phone = phones[0];
} else if !phones.contains(phone) {
    throw `no phone ${phone.to_debug()}; known: ${phones.to_debug()}`;
}
// Android plays `alarm_stream` past silent mode; iOS needs a critical sound.
ha_call("notify", phone, (), #{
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
