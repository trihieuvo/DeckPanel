use std::sync::Arc;

use deckpanel_ipc::{
    AcPolicyDto, FanStateDto, FirmwareStateDto, InhibitorDto, InputModeDto, PresetDto, RgbStateDto,
    State, TuningStateDto,
};
use zbus::message::Header;

use crate::service::Service;

/// The D-Bus object served at `io.github.deckpanel.Daemon1`.
pub struct DaemonInterface {
    pub service: Arc<Service>,
}

fn sender_of(header: &Header<'_>) -> zbus::fdo::Result<String> {
    header
        .sender()
        .map(ToString::to_string)
        .ok_or_else(|| zbus::fdo::Error::AccessDenied("missing sender".into()))
}

#[zbus::interface(name = "io.github.deckpanel.Daemon1")]
impl DaemonInterface {
    async fn get_state(&self) -> zbus::fdo::Result<State> {
        Ok(self.service.get_state().await?)
    }

    async fn set_tdp(
        &self,
        watts: u32,
        #[zbus(header)] header: Header<'_>,
    ) -> zbus::fdo::Result<(u32, u32, u32)> {
        let sender = sender_of(&header)?;
        Ok(self.service.set_tdp(&sender, watts).await?)
    }

    async fn set_power_limits(
        &self,
        spl: u32,
        sppt: u32,
        fppt: u32,
        #[zbus(header)] header: Header<'_>,
    ) -> zbus::fdo::Result<(u32, u32, u32)> {
        let sender = sender_of(&header)?;
        Ok(self
            .service
            .set_power_limits(&sender, spl, sppt, fppt)
            .await?)
    }

    async fn set_profile(
        &self,
        profile: &str,
        #[zbus(header)] header: Header<'_>,
    ) -> zbus::fdo::Result<()> {
        let sender = sender_of(&header)?;
        Ok(self.service.set_profile(&sender, profile).await?)
    }

    async fn set_charge_limit(
        &self,
        percent: u8,
        #[zbus(header)] header: Header<'_>,
    ) -> zbus::fdo::Result<()> {
        let sender = sender_of(&header)?;
        Ok(self.service.set_charge_limit(&sender, percent).await?)
    }

    async fn apply_preset(
        &self,
        name: &str,
        #[zbus(header)] header: Header<'_>,
    ) -> zbus::fdo::Result<()> {
        let sender = sender_of(&header)?;
        Ok(self.service.apply_preset(&sender, name).await?)
    }

    async fn save_preset(
        &self,
        preset: PresetDto,
        #[zbus(header)] header: Header<'_>,
    ) -> zbus::fdo::Result<()> {
        let sender = sender_of(&header)?;
        Ok(self.service.save_preset(&sender, preset).await?)
    }

    async fn delete_preset(
        &self,
        name: &str,
        #[zbus(header)] header: Header<'_>,
    ) -> zbus::fdo::Result<()> {
        let sender = sender_of(&header)?;
        Ok(self.service.delete_preset(&sender, name).await?)
    }

    async fn reset_default_presets(
        &self,
        #[zbus(header)] header: Header<'_>,
    ) -> zbus::fdo::Result<()> {
        let sender = sender_of(&header)?;
        Ok(self.service.reset_default_presets(&sender).await?)
    }

    async fn set_hotkey(
        &self,
        enabled: bool,
        #[zbus(header)] header: Header<'_>,
    ) -> zbus::fdo::Result<()> {
        let sender = sender_of(&header)?;
        Ok(self.service.set_hotkey(&sender, enabled).await?)
    }

    async fn set_input_intercept(
        &self,
        enabled: bool,
        #[zbus(header)] header: Header<'_>,
    ) -> zbus::fdo::Result<()> {
        let sender = sender_of(&header)?;
        Ok(self.service.set_input_intercept(&sender, enabled).await?)
    }

    async fn list_inhibitors(&self) -> zbus::fdo::Result<Vec<InhibitorDto>> {
        Ok(self.service.list_inhibitors().await?)
    }

    async fn power_action(
        &self,
        action: &str,
        #[zbus(header)] header: Header<'_>,
    ) -> zbus::fdo::Result<()> {
        let sender = sender_of(&header)?;
        Ok(self.service.power_action(&sender, action).await?)
    }

    async fn get_fan_state(&self) -> zbus::fdo::Result<FanStateDto> {
        Ok(self.service.get_fan_state().await?)
    }

    async fn set_fan_mode(
        &self,
        mode: &str,
        #[zbus(header)] header: Header<'_>,
    ) -> zbus::fdo::Result<()> {
        let sender = sender_of(&header)?;
        Ok(self.service.set_fan_mode(&sender, mode).await?)
    }

    async fn set_custom_fan_curve(
        &self,
        points: Vec<(u8, u8)>,
        #[zbus(header)] header: Header<'_>,
    ) -> zbus::fdo::Result<Vec<(u8, u8)>> {
        let sender = sender_of(&header)?;
        Ok(self.service.set_custom_fan_curve(&sender, points).await?)
    }

    async fn get_ac_policy(&self) -> zbus::fdo::Result<AcPolicyDto> {
        Ok(self.service.get_ac_policy().await?)
    }

    async fn set_ac_policy(
        &self,
        enabled: bool,
        ac_preset: &str,
        battery_preset: &str,
        #[zbus(header)] header: Header<'_>,
    ) -> zbus::fdo::Result<()> {
        let sender = sender_of(&header)?;
        Ok(self
            .service
            .set_ac_policy(&sender, enabled, ac_preset, battery_preset)
            .await?)
    }

    async fn get_tuning_state(&self) -> zbus::fdo::Result<TuningStateDto> {
        Ok(self.service.get_tuning_state().await?)
    }

    async fn set_cpu_boost(
        &self,
        enabled: bool,
        #[zbus(header)] header: Header<'_>,
    ) -> zbus::fdo::Result<()> {
        let sender = sender_of(&header)?;
        Ok(self.service.set_cpu_boost(&sender, enabled).await?)
    }

    async fn set_gpu_clock(
        &self,
        mhz: u32,
        #[zbus(header)] header: Header<'_>,
    ) -> zbus::fdo::Result<u32> {
        let sender = sender_of(&header)?;
        Ok(self.service.set_gpu_clock(&sender, mhz).await?)
    }

    async fn get_rgb_state(&self) -> zbus::fdo::Result<RgbStateDto> {
        Ok(self.service.get_rgb_state().await?)
    }

    async fn set_rgb(
        &self,
        enabled: bool,
        color: u32,
        brightness: u8,
        effect: u8,
        #[zbus(header)] header: Header<'_>,
    ) -> zbus::fdo::Result<()> {
        let sender = sender_of(&header)?;
        Ok(self
            .service
            .set_rgb(&sender, enabled, color, brightness, effect)
            .await?)
    }

    async fn set_rgb_battery_levels(
        &self,
        green_at: u8,
        blue_at: u8,
        yellow_at: u8,
        #[zbus(header)] header: Header<'_>,
    ) -> zbus::fdo::Result<(u8, u8, u8)> {
        let sender = sender_of(&header)?;
        Ok(self
            .service
            .set_rgb_battery_levels(&sender, green_at, blue_at, yellow_at)
            .await?)
    }

    async fn get_firmware_state(&self) -> zbus::fdo::Result<FirmwareStateDto> {
        Ok(self.service.get_firmware_state().await?)
    }

    async fn set_firmware_option(
        &self,
        option: &str,
        enabled: bool,
        #[zbus(header)] header: Header<'_>,
    ) -> zbus::fdo::Result<()> {
        let sender = sender_of(&header)?;
        Ok(self
            .service
            .set_firmware_option(&sender, option, enabled)
            .await?)
    }

    async fn get_input_mode(&self) -> zbus::fdo::Result<InputModeDto> {
        Ok(self.service.get_input_mode().await?)
    }

    async fn set_input_mode(
        &self,
        mode: &str,
        #[zbus(header)] header: Header<'_>,
    ) -> zbus::fdo::Result<()> {
        let sender = sender_of(&header)?;
        Ok(self.service.set_input_mode(&sender, mode).await?)
    }

    async fn send_key(
        &self,
        key: &str,
        #[zbus(header)] header: Header<'_>,
    ) -> zbus::fdo::Result<()> {
        let sender = sender_of(&header)?;
        Ok(self.service.send_key(&sender, key).await?)
    }
}
