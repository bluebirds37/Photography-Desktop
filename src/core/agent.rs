//! Bounded model planning and local execution. A job stores only the validated
//! recipe and its inputs, so resuming never needs a second model request.
use crate::core::{
    analysis, deflicker,
    image_pipeline::{develop, ToneTable},
    model::{AdjustColumn, Adjustments, Sequence, WorkflowStage},
    render::{self, RenderEvent},
};
use anyhow::{anyhow, bail, ensure, Context, Result};
use crossbeam_channel::Sender;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

#[derive(Clone, Deserialize, Serialize)]
pub struct Config {
    pub base_url: String,
    pub api_key: String,
    #[serde(default)]
    pub model: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            base_url: "http://183.66.204.158:5507/v1".into(),
            api_key: String::new(),
            model: "qwen".into(),
        }
    }
}

impl Config {
    fn path() -> PathBuf {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
            .join("TimelapseAssistant/agent.json")
    }

    pub fn load() -> Result<Self> {
        let path = Self::path();
        if !path.try_exists()? {
            return Ok(Self::default());
        }
        let mut config: Self =
            serde_json::from_slice(&std::fs::read(path)?).context("无法解析本机智能体配置")?;
        if config.model.trim().is_empty() {
            config.model = Self::default().model;
        }
        Ok(config)
    }

    pub fn save(&self) -> Result<()> {
        self.validate()?;
        let path = Self::path();
        std::fs::create_dir_all(path.parent().context("配置目录")?)?;
        let temp = path.with_extension("tmp");
        std::fs::write(&temp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(temp, path)?;
        Ok(())
    }

    pub fn validate(&self) -> Result<()> {
        let url = url::Url::parse(&self.base_url).context("请输入完整的 API 地址")?;
        ensure!(
            matches!(url.scheme(), "http" | "https")
                && url.host().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "API 地址应为 HTTP 或 HTTPS 服务根地址"
        );
        ensure!(!self.model.trim().is_empty(), "请输入模型名称");
        ensure!(
            !self.api_key.trim().is_empty() && !self.api_key.chars().any(char::is_control),
            "请输入有效的 API 密钥"
        );
        Ok(())
    }

    pub fn overridden(&self) -> Self {
        let mut config = self.clone();
        for (name, field) in [
            ("TIMELAPSE_BASE_URL", &mut config.base_url),
            ("TIMELAPSE_MODEL", &mut config.model),
            ("TIMELAPSE_API_KEY", &mut config.api_key),
        ] {
            if let Ok(value) = std::env::var(name) {
                *field = value;
            }
        }
        config
    }

    pub fn test_connection(&self) -> Result<String> {
        self.validate()?;
        let url = format!("{}/models", self.base_url.trim_end_matches('/'));
        let response = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(12))
            .redirects(0)
            .build()
            .get(&url)
            .set("Authorization", &format!("Bearer {}", self.api_key))
            .call()
            .map_err(|err| match err {
                ureq::Error::Status(code, _) => anyhow!("模型服务返回 HTTP {code}"),
                _ => anyhow!("连接失败，请检查服务地址和网络"),
            })?;
        let payload: Value =
            serde_json::from_str(&response.into_string()?).context("模型列表格式错误")?;
        let models = payload["data"]
            .as_array()
            .context("模型服务未返回模型列表")?;
        if models
            .iter()
            .any(|model| model["id"].as_str() == Some(&self.model))
        {
            Ok("连接成功，已找到所选模型".into())
        } else {
            Ok("连接成功，列表中未找到所选模型".into())
        }
    }
}

fn config() -> Result<Config> {
    let config = Config::load()?.overridden();
    config.validate().context("请在设置中检查智能体 API 配置")?;
    Ok(config)
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Task {
    Preview,
    Photo,
    Video,
}

#[derive(Serialize, Deserialize)]
struct Job {
    task: Task,
    selected: usize,
    input: Sequence,
    output: PathBuf,
    #[serde(default)]
    finished: bool,
}

pub enum Event {
    Stage(String),
    Graded(Box<Sequence>),
    Render(RenderEvent),
    Finished(PathBuf),
}

fn check(cancel: &AtomicBool) -> Result<()> {
    ensure!(!cancel.load(Ordering::Relaxed), "已取消");
    Ok(())
}

fn samples(seq: &Sequence, selected: usize, task: Task) -> Result<Value> {
    let n = seq.images.len();
    let mut indices: Vec<usize> = if task == Task::Photo {
        vec![selected]
    } else {
        (0..5).map(|i| (n - 1) * i / 4).collect()
    };
    indices.dedup();
    let mut stats = Vec::new();
    for index in indices {
        let im = &seq.images[index];
        let path = im
            .thumb_path(&seq.folder)
            .context("缺少缩略图，请重新导入")?;
        let img = image::open(path)?.to_rgb8();
        let mut histogram = [0; 10];
        let mut clipped = 0;
        for p in img.pixels() {
            let l = (0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32) / 255.;
            histogram[((l * 10.) as usize).min(9)] += 1;
            if p.0.iter().any(|&c| c >= 250) {
                clipped += 1;
            }
        }
        let count = img.width() * img.height();
        stats.push(json!({"frame":index+1,"iso":im.iso,"ev":im.camera_ev,
            "luma":im.luma,"red_green":im.wb_r,"blue_green":im.wb_b,
            "histogram_percent":histogram.map(|v|v*100/count),"clipped_percent":clipped*100/count}));
    }
    Ok(
        json!({"frames":n,"samples":stats,"fps":seq.render.fps,"resolution":[seq.render.width,seq.render.height]}),
    )
}

fn parse_plan(text: &str) -> Result<Adjustments> {
    let text = text.rsplit("</think>").next().unwrap_or(text);
    let start = text.find('{').context("缺少 JSON 对象")?;
    let mut data: Value = serde_json::Deserializer::from_str(&text[start..])
        .into_iter::<Value>()
        .next()
        .context("JSON 未闭合")??;
    let obj = data.as_object_mut().context("调色参数格式错误")?;
    obj.remove("deflicker");
    ensure!(!obj.is_empty(), "调色参数为空");
    let a: Adjustments = serde_json::from_value(data)?;
    ensure!(!a.is_identity(), "没有有效调色参数");
    ensure!(a.exposure.abs() <= 1.0, "智能调色曝光需在 ±1 EV 内");
    for &col in AdjustColumn::ALL {
        let (min, max, _) = col.range();
        let v = col.get(&a);
        ensure!((min..=max).contains(&v), "{} 超出允许范围", col.label());
    }
    Ok(a)
}

fn plan(
    stats: Value,
    prompt: &str,
    cancel: &AtomicBool,
    tx: &Sender<Event>,
) -> Result<Adjustments> {
    let cfg = config()?;
    let client = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(60))
        .redirects(0)
        .build();
    let url = format!("{}/chat/completions", cfg.base_url.trim_end_matches('/'));
    let mut messages = vec![
        json!({"role":"system","content":"你是摄影调色师，依据原始缩略图统计和用户风格，为整个序列制定统一调色。直方图从黑到白10档，亮度0到1。保留夜景氛围和自然亮度变化，避免高光溢出。只返回一个JSON对象，值必须为数字，禁止文本、范围和单位。可用键 exposure (-1到1 EV), temperature,tint,contrast,highlights,shadows,whites,blacks,saturation,vibrance,dehaze,curve_shadows,curve_darks,curve_lights,curve_highlights,vignette (-100到100), shadow_hue,mid_hue,light_hue (0到360), shadow_sat,mid_sat,light_sat (0到100)。可选 hsl 为8组[色相,饱和度,明度]，按红橙黄绿青蓝紫洋红顺序，每项-100到100。省略零值，适度调整。"}),
        json!({"role":"user","content":format!("风格要求：{prompt}\n图像统计：{stats}")}),
    ];
    for attempt in 0..2 {
        check(cancel)?;
        let _ = tx.send(Event::Stage(format!(
            "{} 正在制定调色方案 · 第 {} 次",
            cfg.model,
            attempt + 1
        )));
        let request = json!({"model":cfg.model,"messages":messages,"temperature":0.15,"max_tokens":2048,"stream":false});
        let response = client
            .post(&url)
            .set("Authorization", &format!("Bearer {}", cfg.api_key))
            .set("Content-Type", "application/json")
            .send_string(&request.to_string());
        let result = match response {
            Ok(r) => r.into_string().context("读取模型响应")?,
            Err(ureq::Error::Status(code, _)) if code == 429 || code >= 500 => {
                if attempt == 0 {
                    log::warn!("模型服务 HTTP {code}，正在重试");
                    continue;
                }
                bail!("模型服务 HTTP {code}");
            }
            Err(e) => return Err(anyhow!("模型请求失败：{e}")),
        };
        check(cancel)?;
        let reply: Value = serde_json::from_str(&result)?;
        let content = reply["choices"][0]["message"]["content"]
            .as_str()
            .context("模型未返回文本")?;
        match parse_plan(content) {
            Ok(a) => return Ok(a),
            Err(e) if attempt == 0 => {
                log::warn!("调色方案校验失败，正在重试: {e}");
                messages.push(json!({"role":"assistant","content":content}));
                messages.push(json!({"role":"user","content":format!("校验失败：{e}。请只返回有效 JSON，所有参数使用单个数字。")}));
            }
            Err(e) => return Err(e),
        }
    }
    bail!("模型未生成可执行方案")
}

fn job_path(folder: &Path) -> PathBuf {
    Sequence::project_dir(folder).join("agent-job.json")
}

fn save_job(job: &Job) -> Result<()> {
    let path = job_path(&job.input.folder);
    let temp = path.with_extension("tmp");
    std::fs::create_dir_all(Sequence::project_dir(&job.input.folder))?;
    std::fs::write(&temp, serde_json::to_vec(job)?)?;
    std::fs::rename(temp, path)?;
    Ok(())
}

pub fn can_resume(folder: &Path) -> bool {
    std::fs::read(job_path(folder))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Job>(&bytes).ok())
        .is_some_and(|job| !job.finished && !job.output.exists())
}

pub fn run(
    mut seq: Sequence,
    selected: usize,
    task: Task,
    prompt: &str,
    cancel: Arc<AtomicBool>,
    tx: Sender<Event>,
) -> Result<()> {
    ensure!(selected < seq.images.len(), "请选择图像");
    ensure!(
        seq.images.iter().all(|im| im.error.is_none()),
        "序列中存在读取失败的图像"
    );
    if task == Task::Video {
        ensure!(render::find_ffmpeg().is_some(), "请先安装 FFmpeg");
    }
    let _ = tx.send(Event::Stage("分析亮度分布与高光".into()));
    let stats = samples(&seq, selected, task)?;
    let mut a = plan(stats, prompt, &cancel, &tx)?;
    check(&cancel)?;
    let _ = tx.send(Event::Stage("试调并校验高光与暗部".into()));
    let sample = &seq.images[if task == Task::Photo {
        selected
    } else {
        seq.images.len() / 2
    }];
    let thumb = image::open(sample.thumb_path(&seq.folder).context("缺少缩略图")?)?;
    let table = ToneTable::new();
    let original = super::image_pipeline::mean_luma(&thumb.to_rgba8());
    for _ in 0..3 {
        let trial = develop(&thumb, &a, None, &table);
        let mean = super::image_pipeline::mean_luma(&trial);
        let clipped = trial
            .pixels()
            .filter(|p| p[0].max(p[1]).max(p[2]) >= 253)
            .count();
        let clip_ratio = clipped as f32 / (trial.width() * trial.height()) as f32;
        if mean > original * 1.65 + 0.025 || clip_ratio > 0.10 {
            a.exposure = (a.exposure - 0.2).max(-1.);
            a.highlights = (a.highlights - 8.).max(-100.);
            a.blacks = a.blacks.min(0.);
        } else {
            break;
        }
    }
    if task == Task::Photo {
        seq.images[selected].adj = a;
    } else {
        for im in &mut seq.images {
            im.adj = a.clone();
        }
        if seq.images.len() > 1 {
            let _ = tx.send(Event::Stage("计算序列去闪烁校正".into()));
            let luma = analysis::visual_curve_cancelable(&seq, &cancel)?;
            check(&cancel)?;
            let options = deflicker::DeflickerOptions::from(&seq.settings);
            let corrected = deflicker::compute_deflicker(&luma, &vec![0.; luma.len()], &options);
            for (im, correction) in seq.images.iter_mut().zip(corrected.ev) {
                im.adj.deflicker = correction.clamp(-1., 1.);
            }
            seq.workflow.visual_deflicker = true;
            seq.workflow.stage = WorkflowStage::Deflicker;
            seq.render.deflicker = true;
        }
    }
    if task == Task::Preview {
        let _ = tx.send(Event::Graded(Box::new(seq)));
        return Ok(());
    }
    let stamp = chrono::Local::now().format("%Y%m%d_%H%M%S_%3f");
    let ext = match task {
        Task::Photo => "jpg",
        _ if seq.render.format == super::model::OutputFormat::Mov => "mov",
        _ => "mp4",
    };
    let output = seq
        .folder
        .join("成片")
        .join(format!("{}_{stamp}.{ext}", seq.name));
    seq.render.write_xmp = false;
    seq.render.output_path = Some(output.clone());
    let job = Job {
        task,
        selected,
        input: seq,
        output,
        finished: false,
    };
    save_job(&job)?;
    let _ = tx.send(Event::Graded(Box::new(job.input.clone())));
    execute(job, cancel, tx)
}

pub fn resume(seq: &Sequence, cancel: Arc<AtomicBool>, tx: Sender<Event>) -> Result<()> {
    let job: Job = serde_json::from_slice(&std::fs::read(job_path(&seq.folder))?)?;
    ensure!(!job.finished && !job.output.exists(), "任务已完成");
    ensure!(
        job.input.folder == seq.folder
            && job.input.images.len() == seq.images.len()
            && job
                .input
                .images
                .iter()
                .zip(&seq.images)
                .all(|(a, b)| a.file_name == b.file_name
                    && a.size == b.size
                    && a.modified == b.modified),
        "序列已变化，请重新生成方案"
    );
    ensure!(
        job.output.parent() == Some(seq.folder.join("成片").as_path()),
        "输出目录不匹配"
    );
    ensure!(job.selected < seq.images.len(), "照片索引超出范围");
    let _ = tx.send(Event::Graded(Box::new(job.input.clone())));
    execute(job, cancel, tx)
}

fn execute(mut job: Job, cancel: Arc<AtomicBool>, tx: Sender<Event>) -> Result<()> {
    check(&cancel)?;
    let seq = &job.input;
    std::fs::create_dir_all(job.output.parent().context("输出目录")?)?;
    if job.task == Task::Photo {
        let _ = tx.send(Event::Stage("导出全分辨率照片".into()));
        let im = &seq.images[job.selected];
        let src = analysis::decode_full(&im.path(&seq.folder))?;
        let img = develop(&src, &im.adj, None, &ToneTable::new());
        check(&cancel)?;
        let temp = job.output.with_extension("part");
        let mut enc =
            image::codecs::jpeg::JpegEncoder::new_with_quality(std::fs::File::create(&temp)?, 95);
        enc.encode_image(&img)?;
        check(&cancel)?;
        std::fs::rename(temp, &job.output)?;
    } else {
        let (rtx, rx) = crossbeam_channel::unbounded();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for ev in rx {
                    let _ = tx.send(Event::Render(ev));
                }
            });
            render::render_sequence(seq, &seq.render, cancel, rtx)
        })?;
    }
    job.finished = true;
    save_job(&job)?;
    let _ = tx.send(Event::Finished(job.output));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_model_output_and_ignores_model_deflicker() {
        let a = parse_plan("```json\n{\"exposure\":0.25,\"deflicker\":3}\n```").unwrap();
        assert_eq!(a.exposure, 0.25);
        assert_eq!(a.deflicker, 0.);
        assert!(parse_plan(r#"{"exposure":3}"#).is_err());
        assert!(parse_plan(r#"{"hsl":[[10,0,0]]}"#).is_err());
        assert!(parse_plan(r#"{"temperature":"warm"}"#).is_err());
    }
}
