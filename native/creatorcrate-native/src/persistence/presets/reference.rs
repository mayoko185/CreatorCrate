//! The system presets and the reference Watermark scale map, as they are
//! stored: normalized settings with their members sorted.

use crate::presets::Type;

pub struct ReferencePreset {
    pub kind: Type,
    pub display_name: &'static str,
    pub system_key: &'static str,
    pub config: &'static str,
}

/// The key of `app_meta` that marks these as established. A later version of
/// them is another key, under which each preset still identified by its
/// `system_key` takes its new settings.
pub const MARKER: &str = "processing_presets.seed_version_2";

pub const SCALE_MAP_KEY: &str = "reference-watermark-scale-map";
pub const SCALE_MAP_NAME: &str = "Reference Watermark Scale Map";
pub const SCALE_MAP: &str = r#"{"1024x1024":0.37,"1248x832":0.35,"1365x2048":0.32,"1365x768":0.35,"1600x2592":0.31,"1664x2496":0.32,"2048x2048":0.37,"2304x2304":0.37,"2496x1664":0.35,"2560x6144":0.28,"3072x3072":0.37,"3328x4992":0.32,"4096x4096":0.37,"4992x3328":0.35,"5376x3072":0.35,"832x1248":0.32,"default":0.1}"#;

pub const PRESETS: [ReferencePreset; 9] = [
    ReferencePreset {
        kind: Type::Watermark,
        display_name: "Patreon Watermark",
        system_key: "watermark-patreon",
        config: r#"{"allowOffCanvas":false,"archiveFormat":"zip","archiveIncludeResized":false,"archivePrefix":"","cbzFrom":"unresized","cbzJpgQuality":85,"cbzPrefix":"watermarked_","containment":"clamp","deleteSource":false,"fixedWatermarkWidthPx":0,"jpegBackground":"white","makeArchives":false,"makeCbz":false,"marginPx":0,"marginRatio":0.02,"maxDimension":null,"mode":"patreon","nudgeX":0,"nudgeXRatio":0,"nudgeY":0,"nudgeYRatio":0,"opacity":1,"outputCategorySlug":"wm","overwrite":true,"position":"bl","primaryFormat":"png","quality":90,"replaceExistingArchives":false,"resizedFormat":null,"resizedSuffix":"_lq_wm","scale":0.25,"scaleBasis":"window","secondaryFormat":null,"setName":"","trimWatermark":true,"unresizedSuffix":"_wm","watermarkBeforeResize":false,"webpLossless":false,"windowAspect":1.777778,"zipBaseName":"watermarked","zipJpgQuality":80,"zipWebpQuality":90}"#,
    },
    ReferencePreset {
        kind: Type::Watermark,
        display_name: "Social Watermark",
        system_key: "watermark-social",
        config: r#"{"allowOffCanvas":false,"archiveFormat":"zip","archiveIncludeResized":false,"archivePrefix":"","cbzFrom":"unresized","cbzJpgQuality":85,"cbzPrefix":"watermarked_","containment":"clamp","deleteSource":true,"fixedWatermarkWidthPx":0,"jpegBackground":"white","makeArchives":false,"makeCbz":false,"marginPx":0,"marginRatio":0.02,"maxDimension":1100,"mode":"social","nudgeX":0,"nudgeXRatio":0,"nudgeY":0,"nudgeYRatio":0,"opacity":1,"outputCategorySlug":"wm-lq","overwrite":true,"position":"bl","primaryFormat":null,"quality":90,"replaceExistingArchives":false,"resizedFormat":"png","resizedSuffix":"_lq_wm","scale":0.25,"scaleBasis":"window","secondaryFormat":null,"setName":"","trimWatermark":true,"unresizedSuffix":"_wm","watermarkBeforeResize":false,"webpLossless":false,"windowAspect":1.777778,"zipBaseName":"watermarked","zipJpgQuality":80,"zipWebpQuality":90}"#,
    },
    ReferencePreset {
        kind: Type::Convert,
        display_name: "WebP 85 — Delete Originals",
        system_key: "convert-webp-85-delete-originals",
        config: r#"{"format":"webp","originalHandling":"delete","quality":85}"#,
    },
    ReferencePreset {
        kind: Type::Convert,
        display_name: "WebP 85 — Move Originals",
        system_key: "convert-webp-85-move-originals",
        config: r#"{"format":"webp","originalHandling":"move","quality":85}"#,
    },
    ReferencePreset {
        kind: Type::WorkflowPrompt,
        display_name: "General",
        system_key: "workflow-general",
        config: r#"{"negative":[{"text":"1girl, 2girl, woman, breasts, (spots:1.1), (dots:1.1), (dust:1.1), (particles:1.1), shine, gloss, laytex, sweatdrop, lowres, (bad), bad anatomy, bad hands, extra digits, multiple views,fewer, extra, missing, text, error, worst quality, jpeg artifacts, low quality, watermark, unfinished, displeasing, oldest, early,chromatic aberration, signature,artistic error, username, scan","type":"remove"}],"positive":[{"text":"masterwork, ","type":"remove"},{"text":", matte skin, skin texture, masterpiece, best quality, absurdres, newest","type":"remove"},{"replacement":"<lora:Illustrious/concept/LoraBYIL_penis_through_leghole:0.8>","search":"<lora:Illustrious\\concept\\LoraBYIL_penis_through_leghole.safetensors:1.0>","type":"replace"},{"replacement":"<lora:Illustrious/concept/erection_under_clothes:0.8>","search":"<lora:Illustrious\\concept\\erection_under_clothes.safetensors:1.0>","type":"replace"},{"replacement":"<lora:Illustrious/concept/erection_under_clothes:0.7>","search":"<lora:Illustrious\\concept\\erection_under_clothes.safetensors:0.8>","type":"replace"},{"text":"<lora:Illustrious\\concept\\Penis Size Slider - Illustrious - V5_alpha1.0_rank4_noxattn_last.safetensors:-1.0>","type":"remove"},{"text":"<lora:Illustrious\\concept\\Penis Size Slider - Illustrious - V5_alpha1.0_rank4_noxattn_last.safetensors:-2.0>","type":"remove"},{"replacement":"<lora:Illustrious/character/SokkaIllustrious9:0.8>","search":"<lora:Illustrious\\character\\SokkaIllustrious9.safetensors:1.0>","type":"replace"},{"replacement":"<lora:Illustrious/character/80144a74-d3c8-4242-9865-5690e2641d0a.TA_trained:0.7>","search":"<lora:Illustrious\\character\\80144a74-d3c8-4242-9865-5690e2641d0a.TA_trained.safetensors:0.8>","type":"replace"},{"text":"<lora:Illustrious\\style\\heightRatioSliderIllustrious.safetensors:-0.4>","type":"remove"},{"text":"<lora:Illustrious\\clothing\\jockstrap.safetensors:1.0>","type":"remove"}]}"#,
    },
    ReferencePreset {
        kind: Type::WorkflowPrompt,
        display_name: "Benji",
        system_key: "workflow-benji",
        config: r#"{"negative":[{"text":"extra abs, ","type":"prepend"}],"positive":[{"text":"<lora:Illustrious\\style\\heightRatioSliderIllustrious.safetensors:0.5>","type":"remove"},{"replacement":"<lora:Mayoko/benji/benji_run15_2026-03-23_1392-40:0.7>","search":"<lora:Mayoko\\benji\\benji_run15_2026-03-23_1392-40.safetensors:0.8>","type":"replace"}]}"#,
    },
    ReferencePreset {
        kind: Type::WorkflowPrompt,
        display_name: "Max",
        system_key: "workflow-max",
        config: r#"{"negative":[{"text":"red penis, ","type":"prepend"}],"positive":[{"replacement":"<lora:Mayoko/max/max_run5_2026-03-23_1600_40:0.7>","search":"<lora:Mayoko\\max\\max_run5_2026-03-23_1600_40.safetensors:0.8>","type":"replace"},{"text":"<lora:Illustrious\\style\\heightRatioSliderIllustrious.safetensors:0.5>","type":"remove"}]}"#,
    },
    ReferencePreset {
        kind: Type::WorkflowPrompt,
        display_name: "Oliver",
        system_key: "workflow-oliver",
        config: r#"{"negative":[],"positive":[{"text":"<lora:Illustrious\\style\\heightRatioSliderIllustrious.safetensors:0.5>","type":"remove"},{"replacement":"<lora:Mayoko/oliver/oliver_run3_2026-05-04-1360-40:0.7>","search":"<lora:Mayoko\\oliver\\oliver_run3_2026-05-04-1360-40.safetensors:0.8>","type":"replace"}]}"#,
    },
    ReferencePreset {
        kind: Type::WorkflowPrompt,
        display_name: "Rory",
        system_key: "workflow-rory",
        config: r#"{"negative":[],"positive":[{"text":"<lora:Illustrious\\style\\heightRatioSliderIllustrious.safetensors:0.5>","type":"remove"},{"replacement":"<lora:Mayoko/rory/rory_run2_2026-06-1280:0.7>","search":"<lora:Mayoko\\rory\\rory_run2_2026-06-1280.safetensors:0.8>","type":"replace"}]}"#,
    },
];
