//! USB HID connection and communication management.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::sleep;
use std::time::Duration;

use hidapi::{HidApi, HidDevice};
use tracing::{debug, error, info, warn};

use crate::protocol::{PRODUCT_ID, SegotepPacket, VENDOR_ID};

/// Device capabilities and status received from device input reports.
#[derive(Debug, Clone, Copy)]
pub struct DeviceInfo {
    /// Hardware model identifier reported by the cooler.
    pub model_id: u8,
    /// Bit mask of capabilities reported by the cooler.
    pub capability_mask: u8,
    /// Whether the cooler supports Fahrenheit display.
    pub is_fahrenheit_capable: bool,
}

/// Manages the HID connection to a Segotep cooler.
pub struct SegotepDevice {
    /// HID subsystem used to discover and open the device.
    api: HidApi,
    /// Open HID handle, if connected.
    device: Option<HidDevice>,
    /// USB vendor identifier used for discovery.
    vendor_id: u16,
    /// USB product identifier used for discovery.
    product_id: u16,
}

impl SegotepDevice {
    /// Creates a new device manager instance with default IDs.
    ///
    /// # Errors
    /// Returns `HidError` if the underlying HID subsystem fails to initialize.
    pub fn new() -> Result<Self, hidapi::HidError> {
        let api = HidApi::new()?;
        Ok(Self {
            api,
            device: None,
            vendor_id: VENDOR_ID,
            product_id: PRODUCT_ID,
        })
    }

    /// Allows overriding VID/PID if using an alternative model.
    ///
    /// # Errors
    /// Returns `HidError` if the underlying HID subsystem fails to initialize.
    pub fn with_custom_ids(vendor_id: u16, product_id: u16) -> Result<Self, hidapi::HidError> {
        let api = HidApi::new()?;
        Ok(Self {
            api,
            device: None,
            vendor_id,
            product_id,
        })
    }

    /// Attempts to connect or reconnect to the USB HID device.
    ///
    /// # Errors
    /// Returns an error message if the HID device fails to open.
    pub fn connect(&mut self) -> Result<(), String> {
        if self.device.is_some() {
            return Ok(());
        }

        if let Err(e) = self.api.refresh_devices() {
            debug!("Device refresh warning: {e}");
        }

        match self.api.open(self.vendor_id, self.product_id) {
            Ok(dev) => {
                info!(
                    "Successfully connected to Segotep device (VID=0x{:04x}, PID=0x{:04x})",
                    self.vendor_id, self.product_id
                );
                self.device = Some(dev);
                Ok(())
            }
            Err(e) => Err(format!(
                "Failed to open device (VID=0x{:04x}, PID=0x{:04x}): {e}",
                self.vendor_id, self.product_id
            )),
        }
    }

    /// Sends a telemetry packet to the AIO screen.
    ///
    /// # Errors
    /// Returns an error message if the write operation fails or the device is not connected.
    pub fn send(&mut self, packet: &SegotepPacket) -> Result<(), String> {
        let data = packet.serialize();

        if let Some(ref dev) = self.device {
            match dev.write(&data) {
                Ok(bytes_written) => {
                    debug!("Sent {bytes_written} bytes to screen");
                    Ok(())
                }
                Err(e) => {
                    warn!("Write failed ({e}), disconnecting device...");
                    self.device = None;
                    Err(format!("Write error: {e}"))
                }
            }
        } else {
            Err("Device is not connected".into())
        }
    }

    /// Read optional incoming report to fetch device hardware capabilities.
    ///
    /// # Errors
    /// Returns an error if the device is not connected.
    pub fn read_info(&mut self, timeout_ms: i32) -> Result<Option<DeviceInfo>, String> {
        self.device.as_ref().map_or_else(
            || Err("Device not connected".into()),
            |dev| {
                let mut buf = [0u8; 64];
                match dev.read_timeout(&mut buf, timeout_ms) {
                    Ok(len) if len >= 10 => {
                        let [
                            _,
                            _,
                            _,
                            _,
                            _,
                            model_id,
                            _,
                            _,
                            capability_mask,
                            fahrenheit,
                            ..,
                        ] = buf;
                        let is_fahrenheit_capable = fahrenheit == 1;

                        Ok(Some(DeviceInfo {
                            model_id,
                            capability_mask,
                            is_fahrenheit_capable,
                        }))
                    }
                    Ok(_) => Ok(None),
                    Err(e) => {
                        debug!("Read info timed out or failed: {e}");
                        Ok(None)
                    }
                }
            },
        )
    }

    /// Runs a resilient update loop with auto-reconnect.
    pub fn run_loop<F>(
        &mut self,
        interval: Duration,
        running: &Arc<AtomicBool>,
        mut get_telemetry: F,
    ) where
        F: FnMut() -> SegotepPacket,
    {
        info!("Starting update loop with interval {interval:?}");

        while running.load(Ordering::Relaxed) {
            if self.device.is_none()
                && let Err(e) = self.connect()
            {
                warn!("{e}. Retrying in 2 seconds...");
                sleep(Duration::from_secs(2));
                continue;
            }

            let packet = get_telemetry();
            if let Err(e) = self.send(&packet) {
                error!("Telemetry send failed: {e}");
            }

            sleep(interval);
        }

        info!("Shutting down device communication...");
    }
}
