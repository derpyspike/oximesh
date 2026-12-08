use crate::raw;
use crate::util::get_union_field;

pub(crate) unsafe fn on_evt(ble_evt: *const raw::ble_evt_t) {
    match (*ble_evt).header.evt_id as u32 {
        raw::BLE_COMMON_EVTS_BLE_EVT_USER_MEM_REQUEST => on_user_mem_request(ble_evt),
        raw::BLE_COMMON_EVTS_BLE_EVT_USER_MEM_RELEASE => on_user_mem_release(ble_evt),
        _ => {}
    }
}

// OXIMESH-PATCH: the SoftDevice raises USER_MEM_REQUEST on the first Prepare
// Write of a long write and waits for `sd_ble_user_mem_reply`. Upstream only
// logged the event, so the peer's long write was never answered and the link
// stalled until the ATT timeout. Reply with no buffer, like Adafruit
// Bluefruit: the SoftDevice then answers (rejects) the queued write instead
// of hanging.
unsafe fn on_user_mem_request(ble_evt: *const raw::ble_evt_t) {
    let ble_evt = &*ble_evt;
    let common_evt = get_union_field(ble_evt, &ble_evt.evt.common_evt);
    trace!("on_user_mem_request conn={:?}", common_evt.conn_handle);
    let ret = raw::sd_ble_user_mem_reply(common_evt.conn_handle, core::ptr::null());
    if let Err(_err) = crate::RawError::convert(ret) {
        warn!("sd_ble_user_mem_reply err {:?}", _err);
    }
}
fn on_user_mem_release(_ble_evt: *const raw::ble_evt_t) {
    trace!("on_user_mem_release");
}
