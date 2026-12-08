//! Bluetooth Low Energy

mod connection;
mod gap;
mod gatt_traits;
mod replies;
mod types;

pub use connection::*;
pub use gap::*;
pub use gatt_traits::*;
pub use types::*;

mod common;

#[cfg(feature = "ble-sec")]
pub mod security;

#[cfg(feature = "ble-central")]
pub mod central;

#[cfg(feature = "ble-peripheral")]
pub mod advertisement_builder;
#[cfg(feature = "ble-peripheral")]
pub mod peripheral;

#[cfg(feature = "ble-gatt-client")]
pub mod gatt_client;

#[cfg(feature = "ble-gatt-server")]
pub mod gatt_server;

#[cfg(feature = "ble-l2cap")]
pub mod l2cap;

use core::mem;

#[cfg(any(feature = "ble-gatt-server", feature = "ble-sec"))]
pub use replies::*;

use crate::util::get_union_field;
use crate::{raw, RawError, Softdevice};

pub(crate) unsafe fn on_evt(ble_evt: *const raw::ble_evt_t) {
    trace!("ble evt {:?}", (*ble_evt).header.evt_id as u32);
    match (*ble_evt).header.evt_id as u32 {
        raw::BLE_EVT_BASE..=raw::BLE_EVT_LAST => common::on_evt(ble_evt),
        raw::BLE_GAP_EVT_BASE..=raw::BLE_GAP_EVT_LAST => gap::on_evt(ble_evt),
        #[cfg(feature = "ble-gatt-client")]
        raw::BLE_GATTC_EVT_BASE..=raw::BLE_GATTC_EVT_LAST => gatt_client::on_evt(ble_evt),
        // OxiMesh: a peripheral without the GATT client asks for a larger MTU
        // with the raw call; keep the connection's MTU right when it lands.
        #[cfg(not(feature = "ble-gatt-client"))]
        raw::BLE_GATTC_EVTS_BLE_GATTC_EVT_EXCHANGE_MTU_RSP => {
            let gattc_evt = get_union_field(ble_evt, &(*ble_evt).evt.gattc_evt);
            if gattc_evt.gatt_status == raw::BLE_GATT_STATUS_SUCCESS as u16 {
                let params = get_union_field(ble_evt, &gattc_evt.params.exchange_mtu_rsp);
                let mtu = params
                    .server_rx_mtu
                    .min(Softdevice::steal().att_mtu)
                    .max(raw::BLE_GATT_ATT_MTU_DEFAULT as u16);
                connection::with_state_by_conn_handle(gattc_evt.conn_handle, |state| {
                    state.att_mtu = mtu;
                });
            }
        }
        #[cfg(feature = "ble-gatt-server")]
        raw::BLE_GATTS_EVT_BASE..=raw::BLE_GATTS_EVT_LAST => gatt_server::on_evt(ble_evt),
        #[cfg(feature = "ble-l2cap")]
        raw::BLE_L2CAP_EVT_BASE..=raw::BLE_L2CAP_EVT_LAST => l2cap::on_evt(ble_evt),
        _ => {}
    }
}

pub fn get_address(_sd: &Softdevice) -> Address {
    unsafe {
        let mut addr: raw::ble_gap_addr_t = mem::zeroed();
        let ret = raw::sd_ble_gap_addr_get(&mut addr);
        unwrap!(RawError::convert(ret), "sd_ble_gap_addr_get");
        Address::from_raw(addr)
    }
}

pub fn set_address(_sd: &Softdevice, addr: &Address) {
    unsafe {
        let ret = raw::sd_ble_gap_addr_set(addr.as_raw());
        unwrap!(RawError::convert(ret), "sd_ble_gap_addr_set");
    }
}
