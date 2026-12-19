use std::sync::Arc;

use deckpanel_ipc::{InhibitorDto, PresetDto, State};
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
}
