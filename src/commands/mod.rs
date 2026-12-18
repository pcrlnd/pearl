//! Command registry.

use crate::cli;

mod audiostretch;
mod downmix;
mod qaac;
mod getdialnorm;
mod getchannels;
mod createsample;
mod thumbnailgen;
mod imagegen;
mod changematrix;
mod substoforced;
mod utf8toansi;
mod ansitoutf8;
mod nfocat;
mod nfopng;
mod img2ansi;
mod sfv;
mod keksh;
mod buzzup;
mod compup;
mod wslremount;
mod winuptime;
mod tooldownloader;

#[derive(Clone, Copy, PartialEq)]
pub enum Group {
    Audio,
    Video,
    Subtitles,
    Nfo,
    Upload,
    System,
}

impl Group {
    /// Display order in the top-level help.
    pub const ALL: [Group; 6] = [
        Group::Audio,
        Group::Video,
        Group::Subtitles,
        Group::Nfo,
        Group::Upload,
        Group::System,
    ];

    pub fn heading(self) -> &'static str {
        match self {
            Group::Audio => "AUDIO",
            Group::Video => "VIDEO",
            Group::Subtitles => "SUBTITLES",
            Group::Nfo => "NFO",
            Group::Upload => "UPLOAD",
            Group::System => "SYSTEM",
        }
    }
}

pub struct Command {
    pub group: Group,
    pub spec: &'static cli::Spec,
    pub run: fn(&cli::Matches) -> i32,
}

pub const COMMANDS: &[Command] = &[
    Command { group: Group::Audio, spec: &audiostretch::SPEC, run: audiostretch::run },
    Command { group: Group::Audio, spec: &downmix::SPEC, run: downmix::run },
    Command { group: Group::Audio, spec: &qaac::SPEC, run: qaac::run },
    Command { group: Group::Audio, spec: &getdialnorm::SPEC, run: getdialnorm::run },
    Command { group: Group::Audio, spec: &getchannels::SPEC, run: getchannels::run },
    Command { group: Group::Video, spec: &createsample::SPEC, run: createsample::run },
    Command { group: Group::Video, spec: &thumbnailgen::SPEC, run: thumbnailgen::run },
    Command { group: Group::Video, spec: &imagegen::SPEC, run: imagegen::run },
    Command { group: Group::Video, spec: &changematrix::SPEC, run: changematrix::run },
    Command { group: Group::Subtitles, spec: &substoforced::SPEC, run: substoforced::run },
    Command { group: Group::Subtitles, spec: &utf8toansi::SPEC, run: utf8toansi::run },
    Command { group: Group::Subtitles, spec: &ansitoutf8::SPEC, run: ansitoutf8::run },
    Command { group: Group::Nfo, spec: &nfocat::SPEC, run: nfocat::run },
    Command { group: Group::Nfo, spec: &nfopng::SPEC, run: nfopng::run },
    Command { group: Group::Nfo, spec: &img2ansi::SPEC, run: img2ansi::run },
    Command { group: Group::Nfo, spec: &sfv::SPEC, run: sfv::run },
    Command { group: Group::Upload, spec: &keksh::SPEC, run: keksh::run },
    Command { group: Group::Upload, spec: &buzzup::SPEC, run: buzzup::run },
    Command { group: Group::Upload, spec: &compup::SPEC, run: compup::run },
    Command { group: Group::System, spec: &wslremount::SPEC, run: wslremount::run },
    Command { group: Group::System, spec: &winuptime::SPEC, run: winuptime::run },
    Command { group: Group::System, spec: &tooldownloader::SPEC, run: tooldownloader::run },
];
