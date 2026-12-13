/** A pair of engraved wings surrounds the same transparent mark as the app. */
const feathers = [
  "M263 244 C232 185 102 201 29 78 C40 155 94 204 205 228 Q241 232 263 244Z",
  "M252 253 C194 219 85 233 33 151 C59 228 137 245 252 253Z",
  "M248 266 C180 244 109 268 46 209 C86 282 179 270 248 266Z",
  "M247 277 C180 270 129 303 69 259 C118 315 182 294 247 277Z",
  "M253 286 C193 298 154 333 101 301 C155 349 216 312 253 286Z",
  "M259 295 C219 317 189 352 139 335 C184 368 231 333 259 295Z",
  "M271 304 C235 328 221 370 176 361 C212 385 253 348 271 304Z",
  "M282 311 C256 338 250 380 217 384 C253 390 276 350 282 311Z",
]

const strands = [
  "M257 241Q201 208 145 200Q81 187 38 107",
  "M254 250C178 227 91 250 46 173",
  "M246 264C164 253 112 277 59 225",
  "M243 278C176 281 134 305 84 271",
  "M249 288C184 311 165 335 117 310",
  "M257 296C214 328 181 355 152 340",
  "M268 306C235 337 212 373 187 364",
  "M279 315Q244 391 226 382",
]

// Deterministic positions avoid twinkling on React re-renders.
const dust = Array.from({ length: 164 }, (_, i) => {
  const phi = i * 2.39996
  const distance = Math.sqrt((i + 1) / 164)
  return [
    320 + Math.cos(phi) * 317 * distance,
    238 + Math.sin(phi) * 229 * distance,
  ]
})

export function Guardian({ logo }: { logo: string }) {
  return (
    <svg
      viewBox="0 0 640 480"
      aria-hidden="true"
      className="guardian"
      fill="none"
    >
      <defs>
        <radialGradient id="aura">
          <stop stopColor="#adcfff" stopOpacity=".33" />
          <stop offset=".45" stopColor="#84b4ff" stopOpacity=".13" />
          <stop offset="1" stopColor="#658dcc" stopOpacity="0" />
        </radialGradient>
        <linearGradient id="feather" x1="0" y1="0" x2="1" y2=".8">
          <stop stopColor="#f4fbff" stopOpacity=".94" />
          <stop offset=".24" stopColor="#c8ddfc" stopOpacity=".56" />
          <stop offset=".6" stopColor="#8eb8ef" stopOpacity=".14" />
          <stop offset="1" stopColor="#c8e3ff" stopOpacity=".03" />
        </linearGradient>
        <linearGradient id="rim" x1="0" x2="1">
          <stop stopColor="#ecf7ff" />
          <stop offset=".55" stopColor="#a5cbfb" stopOpacity=".55" />
          <stop offset="1" stopColor="#c1dfff" stopOpacity=".1" />
        </linearGradient>
        <linearGradient id="orbit" x1="0" y1="0" x2=".2" y2="1">
          <stop stopColor="#afcbf5" stopOpacity=".56" />
          <stop offset=".48" stopColor="#91b9f1" stopOpacity=".05" />
          <stop offset=".85" stopColor="#94bdf3" stopOpacity=".48" />
          <stop offset="1" stopColor="#a9c5e8" stopOpacity=".07" />
        </linearGradient>
        <path
          id="star"
          d="M0 -12C1 -2 2 -1 9 0C2 1 1 2 0 12C-1 2 -2 1 -9 0C-2 -1 -1 -2 0 -12Z"
          fill="#eff8ff"
        />
        <g id="wing">
          {feathers.map((d, i) => (
            <g key={d} opacity={1 - i * 0.069}>
              <path
                d={d}
                fill="url(#feather)"
                stroke="url(#rim)"
                strokeWidth="1.1"
              />
              <path d={strands[i]} stroke="url(#rim)" strokeWidth=".9" />
            </g>
          ))}
          <path
            d="M20 95C51 230 216 161 254 234M17 198C76 327 196 240 254 274M102 347Q186 381 254 302"
            stroke="url(#rim)"
            opacity=".55"
            strokeDasharray="1 6"
            strokeLinecap="round"
          />
        </g>
      </defs>
      <ellipse cx="320" cy="248" rx="322" ry="232" fill="url(#aura)" />
      {dust.map(([x, y], i) => (
        <circle
          key={i}
          cx={x}
          cy={y}
          r={i % 8 === 0 ? 1.6 : 0.88}
          fill="#deedff"
          opacity={0.15 + (i % 6) * 0.12}
        />
      ))}
      <g stroke="url(#orbit)">
        <circle cx="320" cy="238" r="191" />
        <circle
          cx="320"
          cy="238"
          r="179"
          strokeDasharray="1 7"
          strokeWidth="2"
        />
        <circle cx="320" cy="238" r="135" opacity=".65" />
        <circle cx="320" cy="238" r="108" strokeDasharray="2 6" />
      </g>
      <g className="plumes">
        <use href="#wing" />
        <use href="#wing" transform="translate(640 0) scale(-1 1)" />
      </g>
      <g className="spirit">
        <ellipse cx="320" cy="248" rx="135" ry="135" fill="url(#aura)" />
        <g transform="rotate(-8 320 147)">
          <ellipse
            cx="320"
            cy="147"
            rx="73"
            ry="13"
            stroke="#b3d4ff"
            strokeWidth="9"
            opacity=".42"
            className="bloom"
          />
          <ellipse
            cx="320"
            cy="147"
            rx="73"
            ry="13"
            stroke="#d7eaff"
            strokeWidth="2.4"
          />
          <path
            d="M248 149C251 163 380 165 391 150"
            stroke="white"
            strokeWidth="2.6"
          />
          <use href="#star" x="367" y="157" />
        </g>
        <image
          x="250"
          y="174"
          width="140"
          height="140"
          href={logo}
          className="guardian-mark"
        />
      </g>
      <path d="M320 341V432M320 45V112" stroke="url(#orbit)" />
      <path d="M320 63L330 87L320 111L310 87Z" stroke="#bbd9ff" opacity=".6" />
      <g className="starlight">
        <use href="#star" x="320" y="87" />
        <use href="#star" x="320" y="373" />
        <use href="#star" x="164" y="127" />
        <use href="#star" x="502" y="101" />
        <use href="#star" x="530" y="327" />
        <use href="#star" x="104" y="348" />
      </g>
      <circle cx="320" cy="429" r="3" fill="#d2e6ff" />
    </svg>
  )
}
