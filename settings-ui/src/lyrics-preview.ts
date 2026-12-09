import type { AppConfig } from "./types"

export const PREVIEW_LYRIC = "我喜欢的人是你，而不是其他人口中的你。"
const CHAR_DURATION = 420
const LEAD_IN = 600
const HOLD_DURATION = 1200
const CHARACTERS = Array.from(PREVIEW_LYRIC)

type GradientRequest = { played: string; unplayed: string; colorSpace: string; huePath: string }

export class LyricsPreview {
  private config: AppConfig | null = null
  private canvas: HTMLCanvasElement | null = null
  private frame: number | null = null
  private elapsed = 0
  private lastTime: number | null = null
  private colors: string[] = []
  private requestedKey = ""
  private loading = false
  private failed = false
  paused = window.matchMedia("(prefers-reduced-motion: reduce)").matches

  constructor(
    private loadGradient: (request: GradientRequest) => Promise<string[]>,
    private tr: (key: string) => string,
  ) {
    window.addEventListener("resize", () => this.draw())
    document.fonts.addEventListener("loadingdone", () => this.draw())
  }

  update(config: AppConfig): void {
    this.config = config
    const canvas = document.querySelector<HTMLCanvasElement>(".lyrics-preview-canvas")
    if (canvas !== this.canvas) {
      if (canvas && this.failed) this.requestedKey = ""
      this.stop()
      this.canvas = canvas
    }
    if (!this.canvas) return
    if (!this.enabled()) this.stop()
    this.updateNote()
    void this.updateGradient()
    this.start()
  }

  togglePlayback(): void {
    this.paused = !this.paused
    this.stop()
    this.start()
  }

  replay(): void {
    this.elapsed = 0
    this.paused = false
    this.stop()
    this.start()
  }

  private enabled(): boolean {
    return Boolean(this.config?.show_lyrics && this.config.lyrics_char_highlight)
  }

  private updateNote(): void {
    const note = document.querySelector<HTMLElement>(".lyrics-preview-note")
    if (!note || !this.config) return
    const key = !this.config.show_lyrics ? "lyrics_preview_lyrics_off"
      : !this.config.lyrics_char_highlight ? "lyrics_preview_highlight_off"
      : this.failed ? "lyrics_preview_error"
      : [this.config.lyrics_char_color_played, this.config.lyrics_char_color_unplayed].includes("auto")
        ? "lyrics_preview_auto" : "lyrics_preview_hint"
    note.textContent = this.tr(key)
  }

  private gradientRequest(): GradientRequest {
    return {
      played: this.config!.lyrics_char_color_played,
      unplayed: this.config!.lyrics_char_color_unplayed,
      colorSpace: this.config!.lyrics_char_color_space,
      huePath: this.config!.lyrics_char_hue_path,
    }
  }

  private async updateGradient(): Promise<void> {
    if (!this.config || !this.canvas || this.loading || !this.enabled()) return
    const request = this.gradientRequest()
    const key = JSON.stringify(request)
    if (key === this.requestedKey) return
    this.requestedKey = key
    this.loading = true
    this.failed = false
    try {
      const colors = await this.loadGradient(request)
      if (key === JSON.stringify(this.gradientRequest())) this.colors = colors
    } catch (error) {
      if (key === JSON.stringify(this.gradientRequest())) {
        this.failed = true
        this.colors = []
        console.warn("加载歌词预览渐变失败:", error)
      }
    } finally {
      this.loading = false
      this.updateNote()
      this.draw()
      void this.updateGradient()
    }
  }

  private stop(): void {
    if (this.frame !== null) cancelAnimationFrame(this.frame)
    this.frame = null
    this.lastTime = null
  }

  private start(): void {
    this.draw()
    if (!this.canvas || !this.enabled() || this.paused || this.frame !== null) return
    this.frame = requestAnimationFrame(this.tick)
  }

  private tick = (now: number): void => {
    this.frame = null
    if (!this.canvas?.isConnected) return
    if (this.lastTime !== null && !document.hidden) {
      this.elapsed += Math.min(now - this.lastTime, 100)
    }
    this.lastTime = now
    this.draw()
    this.frame = requestAnimationFrame(this.tick)
  }

  private draw(): void {
    const canvas = this.canvas
    const config = this.config
    const ctx = canvas?.getContext("2d")
    if (!canvas || !ctx || !config) return
    const width = canvas.clientWidth
    const height = canvas.clientHeight
    if (!width || !height) return
    const dpr = window.devicePixelRatio || 1
    const pixelWidth = Math.round(width * dpr)
    const pixelHeight = Math.round(height * dpr)
    if (canvas.width !== pixelWidth || canvas.height !== pixelHeight) {
      canvas.width = pixelWidth
      canvas.height = pixelHeight
    }
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0)
    ctx.clearRect(0, 0, width, height)
    const family = `${config.custom_font_path ? '"AppCustomFont", ' : ""}"AppBuiltinFont", "Segoe UI", "Microsoft YaHei UI", sans-serif`
    let fontSize = 22
    ctx.font = `${fontSize}px ${family}`
    let widths = CHARACTERS.map(char => ctx.measureText(char).width)
    const availableWidth = Math.max(1, width - 28)
    const measuredWidth = widths.reduce((sum, value) => sum + value, 0)
    if (measuredWidth > availableWidth) {
      fontSize *= availableWidth / measuredWidth
      ctx.font = `${fontSize}px ${family}`
      widths = CHARACTERS.map(char => ctx.measureText(char).width)
    }
    const totalWidth = widths.reduce((sum, value) => sum + value, 0)
    const startX = (width - totalWidth) / 2
    const cycle = LEAD_IN + (CHARACTERS.length + 1) * CHAR_DURATION + HOLD_DURATION
    const position = (this.elapsed % cycle - LEAD_IN) / CHAR_DURATION
    const charIndex = Math.min(CHARACTERS.length - 1, Math.floor(position))
    const progress = Math.max(0, position - charIndex)
    const halfWidth = fontSize * 0.6
    const boundary = position < 0 ? startX - halfWidth
      : startX + widths.slice(0, charIndex).reduce((sum, value) => sum + value, 0)
        + widths[charIndex] * Math.min(progress, 2)
    const highlight = this.enabled() && this.colors.length > 1 && !this.failed
    ctx.fillStyle = "#ffffff"
    if (highlight) {
      const gradient = ctx.createLinearGradient(boundary - halfWidth, 0, boundary + halfWidth, 0)
      this.colors.forEach((color, index) => gradient.addColorStop(index / (this.colors.length - 1), color))
      ctx.fillStyle = gradient
    }
    ctx.textBaseline = "middle"
    let x = startX
    CHARACTERS.forEach((char, index) => {
      const lift = highlight && config.lyrics_char_lift_animation && position >= 0
        ? index < charIndex ? 1 : index === charIndex ? Math.min(1, progress * CHAR_DURATION / 250) : 0
        : 0
      ctx.fillText(char, x, height / 2 + (highlight && config.lyrics_char_lift_animation ? 2 : 0) - lift * 3)
      x += widths[index]
    })
  }
}
