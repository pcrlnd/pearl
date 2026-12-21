//! Command registry.

use crate::cli;

mod audiostretch;
mod downmix;
mod towav;
mod qaac;
mod getdialnorm;
mod getchannels;
mod spectrogram;
mod spectrocomp;
mod createsample;
mod thumbnailgen;
mod imagegen;
mod changematrix;
mod settitle;
mod substoforced;
mod utf8toansi;
mod ansitoutf8;
mod nfocat;
mod nfopng;
mod img2ansi;
mod sfv;
mod fastgrab;
mod keksh;
mod buzzup;
mod compup;
mod wslremount;
mod winuptime;
mod runat;
mod myip;
mod isoextract;
mod img2ico;
mod rename;
mod tooldownloader;
mod dvdtomkv;
mod chapterextract;
mod dvmerge;
mod dvcrop;

#[derive(Clone, Copy, PartialEq)]
pub enum Group {
    Audio,
    Video,
    Subtitles,
    Nfo,
    Download,
    Upload,
    System,
}

impl Group {
    /// Display order in the top-level help.
    pub const ALL: [Group; 7] = [
        Group::Audio,
        Group::Video,
        Group::Subtitles,
        Group::Nfo,
        Group::Download,
        Group::Upload,
        Group::System,
    ];

    pub fn heading(self) -> &'static str {
        match self {
            Group::Audio => "AUDIO",
            Group::Video => "VIDEO",
            Group::Subtitles => "SUBTITLES",
            Group::Nfo => "NFO",
            Group::Download => "DOWNLOAD",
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
    Command { group: Group::Audio, spec: &towav::SPEC, run: towav::run },
    Command { group: Group::Audio, spec: &qaac::SPEC, run: qaac::run },
    Command { group: Group::Audio, spec: &getdialnorm::SPEC, run: getdialnorm::run },
    Command { group: Group::Audio, spec: &getchannels::SPEC, run: getchannels::run },
    Command { group: Group::Audio, spec: &spectrogram::SPEC, run: spectrogram::run },
    Command { group: Group::Audio, spec: &spectrocomp::SPEC, run: spectrocomp::run },
    Command { group: Group::Video, spec: &createsample::SPEC, run: createsample::run },
    Command { group: Group::Video, spec: &dvdtomkv::SPEC, run: dvdtomkv::run },
    Command { group: Group::Video, spec: &thumbnailgen::SPEC, run: thumbnailgen::run },
    Command { group: Group::Video, spec: &imagegen::SPEC, run: imagegen::run },
    Command { group: Group::Video, spec: &changematrix::SPEC, run: changematrix::run },
    Command { group: Group::Video, spec: &settitle::SPEC, run: settitle::run },
    Command { group: Group::Video, spec: &chapterextract::SPEC, run: chapterextract::run },
    Command { group: Group::Video, spec: &dvmerge::SPEC, run: dvmerge::run },
    Command { group: Group::Video, spec: &dvcrop::SPEC, run: dvcrop::run },
    Command { group: Group::Subtitles, spec: &substoforced::SPEC, run: substoforced::run },
    Command { group: Group::Subtitles, spec: &utf8toansi::SPEC, run: utf8toansi::run },
    Command { group: Group::Subtitles, spec: &ansitoutf8::SPEC, run: ansitoutf8::run },
    Command { group: Group::Nfo, spec: &nfocat::SPEC, run: nfocat::run },
    Command { group: Group::Nfo, spec: &nfopng::SPEC, run: nfopng::run },
    Command { group: Group::Nfo, spec: &img2ansi::SPEC, run: img2ansi::run },
    Command { group: Group::Nfo, spec: &sfv::SPEC, run: sfv::run },
    Command { group: Group::Download, spec: &fastgrab::SPEC, run: fastgrab::run },
    Command { group: Group::Upload, spec: &keksh::SPEC, run: keksh::run },
    Command { group: Group::Upload, spec: &buzzup::SPEC, run: buzzup::run },
    Command { group: Group::Upload, spec: &compup::SPEC, run: compup::run },
    Command { group: Group::System, spec: &wslremount::SPEC, run: wslremount::run },
    Command { group: Group::System, spec: &winuptime::SPEC, run: winuptime::run },
    Command { group: Group::System, spec: &runat::SPEC, run: runat::run },
    Command { group: Group::System, spec: &myip::SPEC, run: myip::run },
    Command { group: Group::System, spec: &isoextract::SPEC, run: isoextract::run },
    Command { group: Group::System, spec: &img2ico::SPEC, run: img2ico::run },
    Command { group: Group::System, spec: &rename::SPEC, run: rename::run },
    Command { group: Group::System, spec: &tooldownloader::SPEC, run: tooldownloader::run },
];
