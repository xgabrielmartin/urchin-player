use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use anyhow::{Result, anyhow};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use super::Shared;
use super::player::new_ring;
use super::renderer::Renderer;
use crate::ring::Ring;
use crate::trace::tlog;

pub(super) struct Output {
    _stream: cpal::Stream,
    pub(super) ring: Arc<Ring>,
    pub(super) rate: u32,
    pub(super) name: String,
    pub(super) id: Option<cpal::DeviceId>,
    lost: Arc<AtomicBool>,
}

impl Output {
    pub(super) fn open(host: &cpal::Host, shared: &Arc<Shared>) -> Result<Output> {
        let began = Instant::now();
        let opened = open_output(host, shared);
        let ms = began.elapsed().as_millis();
        match &opened {
            Ok(o) => tlog!("output opened: {} at {} Hz, took {ms} ms", o.name, o.rate),
            Err(e) => tlog!("output failed to open after {ms} ms: {e}"),
        }
        opened
    }

    pub(super) fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Relaxed)
    }
}

fn build<T>(device: &cpal::Device, config: cpal::StreamConfig, mut renderer: Renderer, lost: Arc<AtomicBool>) -> Result<cpal::Stream>
where
    T: cpal::SizedSample + cpal::FromSample<f32>,
{
    let lost_here = lost.clone();
    let on_error = move |e: cpal::Error| {
        if matches!(e.kind(), cpal::ErrorKind::DeviceNotAvailable | cpal::ErrorKind::StreamInvalidated | cpal::ErrorKind::DeviceChanged) {
            lost.store(true, Ordering::Relaxed);
        }
    };
    let data = move |out: &mut [T], _: &cpal::OutputCallbackInfo| {
        if lost_here.load(Ordering::Relaxed) {
            out.fill(T::EQUILIBRIUM);
        } else {
            renderer.fill(out);
        }
    };
    Ok(device.build_output_stream(config, data, on_error, None)?)
}

fn open_output(host: &cpal::Host, shared: &Arc<Shared>) -> Result<Output> {
    let default = host.default_output_device().ok_or_else(|| anyhow!("no audio output device"))?;
    let id = default.id().ok();
    let device = id.as_ref().and_then(|id| host.output_devices().ok()?.find(|d| d.id().ok().as_ref() == Some(id))).unwrap_or(default);
    let name = device_name(&device).unwrap_or_else(|| "default output".into());
    let supported = keep_cd_rate(&device, device.default_output_config()?);
    let format = supported.sample_format();
    let config: cpal::StreamConfig = supported.into();
    let rate = config.sample_rate;
    let channels = config.channels as usize;
    tlog!("output config: {channels} channels, {format:?}, buffer size {:?}", config.buffer_size);

    let ring = new_ring(rate);
    let lost = Arc::new(AtomicBool::new(false));
    let renderer = Renderer::new(shared.clone(), ring.clone(), channels, rate);
    let stream = match format {
        cpal::SampleFormat::F32 => build::<f32>(&device, config, renderer, lost.clone())?,
        cpal::SampleFormat::I16 => build::<i16>(&device, config, renderer, lost.clone())?,
        cpal::SampleFormat::U16 => build::<u16>(&device, config, renderer, lost.clone())?,
        cpal::SampleFormat::I32 => build::<i32>(&device, config, renderer, lost.clone())?,
        cpal::SampleFormat::I24 => build::<cpal::I24>(&device, config, renderer, lost.clone())?,
        other => return Err(anyhow!("unsupported output sample format {other:?}")),
    };
    stream.play()?;
    #[cfg(test)]
    shared.opens.fetch_add(1, Ordering::Relaxed);
    Ok(Output { _stream: stream, ring, rate, name, id, lost })
}

#[cfg(all(unix, not(target_os = "macos")))]
fn keep_cd_rate(device: &cpal::Device, default: cpal::SupportedStreamConfig) -> cpal::SupportedStreamConfig {
    let Ok(mut ranges) = device.supported_output_configs() else { return default };
    ranges
        .find(|r| r.sample_format() == default.sample_format() && r.channels() == default.channels() && r.contains_rate(cpal::SAMPLE_RATE_CD))
        .map_or(default, |r| r.with_sample_rate(cpal::SAMPLE_RATE_CD))
}

#[cfg(not(all(unix, not(target_os = "macos"))))]
fn keep_cd_rate(_device: &cpal::Device, default: cpal::SupportedStreamConfig) -> cpal::SupportedStreamConfig {
    default
}

pub(super) fn default_output_id(host: &cpal::Host) -> Option<cpal::DeviceId> {
    host.default_output_device()?.id().ok()
}

pub(super) fn listed_outputs(host: &cpal::Host) -> Option<(Vec<cpal::DeviceId>, bool)> {
    let devices = host.output_devices().ok()?;
    let mut ids = Vec::new();
    let mut unreadable = false;
    for d in devices {
        match d.id() {
            Ok(id) => ids.push(id),
            Err(_) => unreadable = true,
        }
    }
    Some((ids, unreadable))
}

pub(super) fn device_name(device: &cpal::Device) -> Option<String> {
    device.description().ok().map(|d| d.name().to_string())
}

pub(super) fn output_name(host: &cpal::Host, id: &cpal::DeviceId) -> String {
    host.output_devices()
        .ok()
        .and_then(|mut all| all.find(|d| d.id().ok().as_ref() == Some(id)))
        .and_then(|d| device_name(&d))
        .unwrap_or_else(|| id.to_string())
}

pub(super) fn trace_outputs(host: &cpal::Host) {
    let default = default_output_id(host);
    for id in listed_outputs(host).map(|(ids, _)| ids).unwrap_or_default() {
        let mark = if Some(&id) == default.as_ref() { "  <-- system default" } else { "" };
        tlog!("output at startup: {} [{id}]{mark}", output_name(host, &id));
    }
    if default.is_none() {
        tlog!("no system default output at startup");
    }
}
