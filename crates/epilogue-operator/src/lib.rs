//! Cliente Rust puro do Epilogue Operator SDK (Wire Protocol v1).
//!
//! Suporta GB Operator (firmware ≥ 10.1.0) e SN Operator (firmware ≥ 1.1.0)
//! via porta serial USB CDC ACM, com abstração [`Transport`] para testes sem
//! hardware físico.
//!
//! Referência oficial: <https://www.epilogue.co/developers>

pub mod client;
pub mod crc;
pub mod header;
#[cfg(any(test, feature = "mock"))]
pub mod mock;
pub mod protocol;
pub mod transport;
pub mod types;

pub use client::{LoadedCartridgeRom, LoadedCartridgeSave, Operator, DEFAULT_ROM_CHUNK_SIZE};
pub use crc::{crc32_mpeg2, crc32_zlib, crc32_zlib_update};
pub use header::{parse_gb_header, parse_gba_header, parse_rom_header, CartHeaderInfo};
pub use protocol::{decode_rtc4513, encode_rtc4513, parse_signature};
pub use transport::{list_operator_ports, SerialTransport, Transport};
pub use types::{
    build_camera_matrix, camera_gray_to_xrgb8888, decode_camera_frame, CameraSettings, Cartridge,
    DetectedPort, DeviceKind, LedConfig, LedEffect, Op, OperatorError, OperatorInfo, Platform,
    Rtc4513, SensorKind, SensorReading, Status, ALIGN, CAMERA_FRAME_SIZE, CAMERA_HEIGHT,
    CAMERA_WIDTH, COMMAND_SIZE, PACKET_SIZE, PROTOCOL_VERSION, RTC_SIZE, SIGNATURE_SIZE,
    USB_PRODUCT_ID_GB_OPERATOR, USB_PRODUCT_ID_RESERVED, USB_PRODUCT_ID_SN_OPERATOR,
    USB_VENDOR_ID,
};
