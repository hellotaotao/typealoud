# Privacy

TypeAloud is built so that your voice stays on your computer. This page lists every connection the
app makes and exactly what the anonymous usage statistics contain.

[中文版见下方](#隐私说明)

## What never leaves your computer

- **Audio**, when you use a local engine (Qwen3-ASR or Nemotron). Speech becomes text on this machine.
- **Transcribed text, History and the dictionary.** They are stored only in the app's data folder.
  The one exception is AI polish, off unless you turn it on: it sends each finished transcript's
  text and the dictionary's words (listed below).
- **API keys** you enter, apart from being sent to the provider they belong to.

TypeAloud has no account and no sign-up.

On Linux, inserting text that is not plain English borrows the clipboard for a moment and then
puts back what was there; nothing from the clipboard is written to disk or sent. On Wayland, the permission
token from the desktop is kept in `linux-portal.json` in the app data folder.

## Connections the app makes

| When | Where | What is sent |
| --- | --- | --- |
| At startup and every 24 hours | GitHub (`github.com`) or the TypeAloud website (`typealoud.app`) | A request for the latest version manifest. No data about you or your use. |
| When you download a local model, the Nemotron runtime or the optional GPU pack (the engine for Qwen comes with the app) | Hugging Face, ModelScope, GitHub, Cloudflare R2 (`models.typealoud.app`), or the TypeAloud mirror on Vercel (`typealoud.app`) | Ordinary file downloads. |
| After an app update, if an installed GPU pack needs replacement | GitHub, Cloudflare R2 or the TypeAloud website | Only the updated pack. Downloads retry later if offline; no recordings or model weights are sent. |
| Only if you choose OpenAI | OpenAI, directly with your own key | The recorded audio of each dictation, and the dictionary's words (for an automatic replacement, only the corrected spelling). TypeAloud's servers are not involved. |
| Only if you choose OpenRouter | OpenRouter, directly with your own key; OpenRouter passes the audio to the company running the chosen model (for Qwen, a hosting provider such as DeepInfra; for MAI, Microsoft Azure) | The recorded audio of each dictation, the app's name in OpenRouter's attribution headers, and, with the MAI model only, the dictionary's words (for an automatic replacement, only the corrected spelling). TypeAloud's servers are not involved. |
| Only if you turn on AI polish with your OpenAI key | OpenAI, directly with your own key | The text of each finished dictation, except very short ones, and the dictionary's words (for an automatic replacement, only the corrected spelling). Never the audio or History. TypeAloud's servers are not involved. |
| Only if you turn on AI polish with your OpenRouter key | OpenRouter, directly with your own key; OpenRouter passes the text only to OpenAI | The same text and dictionary words, and the app's name in OpenRouter's attribution headers. TypeAloud's servers are not involved. |
| Once a day, unless turned off | PostHog, EU region (Frankfurt) | Anonymous usage statistics, described below. |

With AI polish on, the app may also send a connection probe to the configured AI polish provider
when you finish recording. It carries no audio, text, dictionary words, or API key.

## Anonymous usage statistics

These tell us how many people use TypeAloud, whether they come back day after day, and how much they
dictate. They are on by default. The onboarding privacy page and **Settings → App Settings → Anonymous usage
statistics** both carry the switch.

### What is sent

One row per day on which the app ran, sent the following day:

```json
{
  "event": "daily_usage",
  "distinct_id": "3f2b8c1e-5a7d-4e9b-9c3a-1d2e4f6a8b0c",
  "timestamp": "2026-09-29T12:00:00+09:30",
  "properties": {
    "date": "2026-09-29",
    "dictations": 37,
    "failures": 1,
    "inserted_chars": 2860,
    "engine": "local/qwen3-asr-0.6b-q8_0",
    "app_version": "1.19.0",
    "os": "macos",
    "os_version": "15.6",
    "arch": "aarch64",
    "time_zone": "Australia/Adelaide"
  }
}
```

- `distinct_id` is a random ID created on this computer. It is not derived from your hardware,
  account, name or anything else, and it is linked to nothing but these rows.
- `dictations` and `failures` count recordings that finished or failed. `inserted_chars` is only a
  number of characters.
- `time_zone` is the name of the time zone the computer is set to. It tells us roughly which parts of
  the world TypeAloud is used in, without looking at your IP address.

On each day the app runs, about a minute after it starts, it also sends one `app_active` event that
carries only the date (plus the app version, OS, OS version, architecture and time zone shown above).
It is sent the same day, so a day counts as active even if the app is not opened again on a later day.

In addition, a few one-off events describe the first run, each sent at most once per install:
the onboarding step reached (`onboarding_step`: welcome, privacy, engine, polish, microphone, accessibility,
shortcut, practice), finishing onboarding (`onboarding_completed`), and whether the very first dictation
worked, failed or ended without any text (`first_dictation`).

Once per app version, on its first launch, `setup_baseline` says whether this looks like a new
install, an update (with the version it came from) or can't be told, and whether the selected engine
was ready, still needed its model downloaded, or still needed an API key. The version number the
app last ran is kept in a small local file for this, also when statistics are off. When a dictation
first works on a version, `first_success` names the engine. Each event also carries the app version
that recorded it.

Each local model download sends one `model_download` event when it ends: the model name, whether it
finished, failed or was cancelled, whether it switched to a backup download source or resumed an
interrupted file, and, unless it finished, roughly how far it got (0, under 25%, 25–50%, 50–75%, over
75%, 100%). A failed download adds what went wrong, as fixed labels: which file (model, audio encoder
or runtime), the step (for example connecting, downloading, checking the file, unpacking), the kind of
error (for example timeout, certificate not trusted, file locked by another program, checksum
mismatch), the download source (Hugging Face, ModelScope, GitHub, Cloudflare R2, or TypeAloud's
Vercel mirror), and the HTTP status or system error number. Each download source that failed along the way is listed
the same way (source name, error kind, status or error number), also when a later source then
succeeded. The event also says how long the download took, whether it was started again after an
earlier try or started by the setup guide on its own (or "unknown" when the app can't tell), and, for each file, every source it tried in
order: the source name or "already on disk", what kind of server answered (the source's own site,
its download CDN, another server, or unknown when nothing answered), whether it asked to continue a
partial file and whether the server did, and how that try ended (finished, cancelled, or the same
error label as above). When a server refuses a file (HTTP 403), a fixed label says why, read from the
first few KB of its error reply, which is then thrown away: the download link expired, its signature
didn't match, access denied, or unknown. The event also says whether a backup source rescued a
download after another failed, whether the computer's time zone put mainland-China download sources
first, and, on Windows, which kind of proxy downloads go through (none, a proxy set in the system or
in environment variables, or an automatic configuration script), never its address. Never the error text, a web address, a server or host name, an IP address,
response headers or a file path. When a download starts, `model_download_started` sends the model
name and the same label for how it started, so a download that never reported back can be told apart
from one that never started.

An app update check sends one `app_update` event if it downloads an update, fails, or has to try a
backup source. A failed installation also sends one. The event includes the result, the update version
when known, whether a backup worked, whether the mainland-China mirror was tried first based on the
computer's time zone, and each attempt's source category (GitHub, TypeAloud, or other), step, outcome,
and HTTP status when available. It contains no URLs, hostnames, file paths, or raw error text.

Nothing is sent before you have passed the onboarding privacy page, or finished or skipped the setup
guide.

### What is never sent

Audio, transcribed or inserted text, the dictionary, History, file paths, device names, API keys,
the apps you type into, and your IP address. The app asks PostHog to skip IP geolocation and person
profiles, and the project is set to discard IP addresses.

### How much and how often

Usually one request per day of about half a kilobyte, over HTTPS. The app checks for something to send
about a minute after it starts and then every hour. Passing the privacy page, the start and end of a
model download, the first dictation, the first one that works on a version, and finishing onboarding
send what is waiting right away. If the computer is offline, the
counts wait on disk and are sent later; anything older than 30 days is dropped.

### Seeing and turning it off

- **Settings → App Settings → View what is sent** shows the exact content of the next upload, including
  today's running count.
- Turning the switch off stops recording and sending at once and deletes the counts not yet sent,
  including the random ID. Turning it back on starts with a new ID.
- Development builds never send anything.

Data is kept for at most 12 months, is used only to understand how TypeAloud is used, and is never
sold or shared.

---

# 隐私说明

TypeAloud 的设计原则是声音留在你的电脑上。本页列出 App 发起的每一种网络连接，以及匿名使用统计的具体内容。

## 不会离开你电脑的东西

- **录音**：使用本地引擎（Qwen3-ASR 或 Nemotron）时，语音在本机转成文字。
- **转写出的文字、历史记录和词典**：只保存在 App 的数据文件夹里。唯一的例外是 AI 润色，默认关闭，开了才会发送每次听写的文字和词典里的词（见下表）。
- **你填写的 API key**：只发给它所属的服务商。

TypeAloud 没有账号，也不需要注册。

在 Linux 上，输入中文等非英文文字时会短暂借用剪贴板，随后放回原来的内容；剪贴板里的内容不会被存盘，也不会被发送。Wayland 桌面发给 App 的授权凭证保存在应用数据目录的 `linux-portal.json` 里。

## App 会发起的连接

| 什么时候 | 连到哪里 | 发送什么 |
| --- | --- | --- |
| 启动时，之后每 24 小时 | GitHub（`github.com`）或 TypeAloud 官网（`typealoud.app`） | 请求最新版本清单，不含任何关于你或你使用情况的数据 |
| 下载本地模型、Nemotron 运行包或可选的显卡加速包时（千问的引擎已包含在 App 里） | Hugging Face、ModelScope、GitHub、Cloudflare R2（`models.typealoud.app`）或 TypeAloud 的 Vercel 镜像（`typealoud.app`） | 普通的文件下载 |
| App 更新后，已安装的显卡加速包需要更新时 | GitHub、Cloudflare R2 或 TypeAloud 官网 | 只下载新的加速包。离线时稍后重试，不发送录音或模型权重。 |
| 仅当你选择 OpenAI | OpenAI，用你自己的 key 直连 | 每次听写的录音和词典，不经过 TypeAloud 的服务器 |
| 仅当你选择 OpenRouter | OpenRouter，用你自己的 key 直连；OpenRouter 再把录音交给运行所选模型的公司（千问是 DeepInfra 等托管商，MAI 是微软 Azure） | 每次听写的录音、OpenRouter 署名请求头里的应用名称；只有用 MAI 模型时才发送词典。不经过 TypeAloud 的服务器 |
| 仅当你打开 AI 润色并用自己的 OpenAI key | OpenAI，用你自己的 key 直连 | 每次听写完成后的文字（很短的不发）和词典里的词（自动替换只发改正后的写法）。不发送录音和历史记录，不经过 TypeAloud 的服务器 |
| 仅当你打开 AI 润色并用自己的 OpenRouter key | OpenRouter，用你自己的 key 直连；OpenRouter 只把文字转给 OpenAI | 同样的文字和词典里的词，以及 OpenRouter 署名请求头里的应用名称，不经过 TypeAloud 的服务器 |
| 每天一次（可关闭） | PostHog 欧盟节点（法兰克福） | 匿名使用统计，见下文 |

开启 AI 润色后，App 也可能在录音结束时向所用的润色服务发一次请求，提前建立连接。
这个请求不发送录音、文字、词典或 API key。

## 匿名使用统计

用来了解有多少人在用 TypeAloud、是不是每天都回来用、平均听写多少。默认开启，引导里的隐私页和**设置 → 应用设置 → 匿名使用统计**都有开关。

### 发送什么

App 运行过的每一天对应一条，第二天发出：

```json
{
  "event": "daily_usage",
  "distinct_id": "3f2b8c1e-5a7d-4e9b-9c3a-1d2e4f6a8b0c",
  "timestamp": "2026-09-29T12:00:00+09:30",
  "properties": {
    "date": "2026-09-29",
    "dictations": 37,
    "failures": 1,
    "inserted_chars": 2860,
    "engine": "local/qwen3-asr-0.6b-q8_0",
    "app_version": "1.19.0",
    "os": "macos",
    "os_version": "15.6",
    "arch": "aarch64",
    "time_zone": "Australia/Adelaide"
  }
}
```

- `distinct_id` 是在这台电脑上随机生成的 ID，不来自硬件、账号、姓名或任何其他信息，除了这些统计行之外不和任何东西关联。
- `dictations`、`failures` 是完成和失败的录音次数，`inserted_chars` 只是一个字数。
- `time_zone` 是电脑设置的时区名，用来大致了解 TypeAloud 在哪些地区有人用，不需要查看你的 IP 地址。
- App 运行的每一天，启动约一分钟后还会发一条 `app_active`，只带日期（以及上面那些应用版本、系统、系统版本、架构和时区）。它当天就发出，所以即使之后没再打开 App，这一天也会算作活跃。
- 另外还有几条首次使用时的一次性事件，每个安装最多发一次：引导走到了哪一步（`onboarding_step`）、完成引导（`onboarding_completed`）、第一次听写是成功、失败还是没有得到文字（`first_dictation`）。
- 每个版本第一次启动时发一条 `setup_baseline`：看起来是新装、升级（附上之前的版本号）还是判断不了，以及当前选的引擎是可以直接用、还要下载模型，还是还缺 API key。为此应用会在本机一个小文件里记下上次运行的版本号，统计关闭时也会记。每个版本第一次听写成功时发一条 `first_success`，带上引擎名。这些事件都带着记录它的应用版本号。
- 每次下载本地模型，结束时发一条 `model_download`：模型名，成功、失败还是取消，有没有换到备用下载源、有没有接着之前中断的文件续传；没成功的话再加一个大致进度（0、不到 25%、25–50%、50–75%、75% 以上、100%）。下载失败时还会用固定标签说明出了什么问题：哪个文件（模型、音频编码器还是运行包）、哪一步（比如连接、下载、校验文件、解压）、错误类型（比如超时、证书不受信任、文件被其他程序占用、校验和不符）、下载源的名字（Hugging Face、ModelScope、GitHub、Cloudflare R2 或 TypeAloud 的 Vercel 镜像）、HTTP 状态码或系统错误号。服务器拒绝下载（HTTP 403）时，再用一个固定标签说明原因：下载链接过期、签名不符、拒绝访问或未知；这是从它返回的错误信息开头几 KB 里读出来的，读完就丢掉。还会带上：有没有在别的源失败后靠备用源下载成功；电脑时区是否让中国大陆的下载源排在前面；Windows 上下载走的是哪类代理（没有、系统或环境变量里设的代理、自动配置脚本），不含代理地址。中途失败过的每个下载源也按同样方式列出（下载源名字、错误类型、状态码或错误号），即使后面换的源下载成功了也会列。另外还会带上：这次下载用了多久；是之前试过之后再次开始，还是首次设置向导自动开始的（判断不了就记"未知"）；每个文件依次试过哪些源，每一次记下源的名字（或"本机已有文件"）、最后是哪类服务器应答的（下载源自己的网站、它的下载 CDN、其他服务器，没收到应答就记未知）、有没有请求接着已下载的部分续传以及服务器是否照办，以及这次的结果（完成、取消，或上面那种错误标签）。绝不包含报错原文、网址、服务器或主机名、IP 地址、响应头或文件路径。开始下载时发一条 `model_download_started`：模型名和同样的"怎么开始的"标签，用来区分"开始了但没有结果"和"根本没开始"。

- 检查应用更新时，如果下载了更新、检查或下载失败，或试了备用源，会发一条 `app_update`。安装失败也会发一条。它记录结果、已知的目标版本、备用源是否奏效、电脑时区是否让中国大陆镜像排在前面，以及每次尝试的来源类别（GitHub、TypeAloud 或其他）、步骤、结果和可取得的 HTTP 状态码。不含网址、主机名、文件路径或报错原文。

在你看过引导里的隐私页，或者完成、跳过引导之前，什么都不会发送。

### 绝不发送

录音、转写或输入的文字、词典、历史记录、文件路径、设备名、API key、你在哪个应用里打字，以及你的 IP 地址。App 要求 PostHog 不做 IP 定位、不建用户档案，项目本身也设置为丢弃 IP。

### 多大、多久一次

通常每天一次请求，约 0.5 KB，走 HTTPS。App 启动约一分钟后检查一次有没有要发的内容，之后每小时检查一次。看过隐私页、模型下载开始和结束、第一次听写、每个版本第一次听写成功、完成引导时，会立即发送当时等待发送的内容。电脑离线时计数先存在本地，联网后补发；超过 30 天的直接丢弃。

### 查看和关闭

- **设置 → 应用设置 → 查看发送的内容**会显示下一次上传的原始内容，包括今天到目前为止的计数。
- 关掉开关后立即停止记录和发送，本地还没发出的计数连同随机 ID 一起删除。重新打开会生成新的 ID。
- 开发版从不发送。

数据最多保存 12 个月，只用来了解 TypeAloud 的使用情况，不出售，也不分享给任何人。
