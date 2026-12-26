# Game Overlay (Pure Rust)

External Game Overlay น้ำหนักเบาสำหรับ Windows 10/11 เขียนด้วย **Pure Rust** (`eframe` / `egui`) สำหรับลอยทับหน้าจอเกมในโหมด **Borderless Windowed** โดย **ไม่ทำ DLL Injection** เพื่อความปลอดภัยจากระบบ Anti-Cheat

ช่วยแสดงนาฬิกา สถานะฮาร์ดแวร์ (CPU / RAM / GPU) จดโน้ตกันลืม/สูตรเกม พร้อม **Game Boost Mode** สำหรับลดโหลดเบื้องหลังตอนเล่นเกม และ **AFK Mode** สำหรับออนเกมทิ้งไว้แบบประหยัดไฟและลดความร้อน

---

## ความสามารถหลัก (Features)

### หน้าต่าง Overlay และการแสดงผล
- **Frameless, Transparent & Always-on-Top:** หน้าต่างไร้กรอบ พื้นหลังโปร่งแสง ลอยอยู่บนสุดเสมอ ปรับความโปร่งใส (`Opacity`), ตำแหน่ง และขนาดได้
- **ซ่อนจาก Taskbar และอยู่ใน System Tray (ไอคอนที่ซ่อน):** ไม่แสดงแท็บบนแถบ Taskbar ด้านล่างและไม่รบกวน `Alt + Tab` แต่ยังคงทำงานอยู่ในถาดไอคอนมุมขวาล่าง พร้อมเมนูคลิกขวาควบคุมทุกโหมด และคลิกซ้ายเพื่อซ่อน/แสดงหน้าต่าง Overlay ได้ทันที
- **รองรับภาษาไทยอัตโนมัติ:** โหลดฟอนต์ fallback จาก Windows (`tahoma.ttf` หรือ `LeelawUI.ttf`) เพื่อให้โน้ตภาษาไทยและเมนูแสดงผลชัดเจน
- **Locked Mode & Interactive Mode (`Alt + O`):**
  - **Locked Mode (โหมดเล่นเกม):** เปิดใช้งาน Click-Through เมาส์จะคลิกทะลุไปยังตัวเกมด้านล่าง และซ่อนปุ่มควบคุมทั้งหมด
  - **Interactive Mode (โหมดแก้ไข):** ปิด Click-Through เพื่อพิมพ์โน้ต ย้ายหน้าต่าง ปรับขนาด และตั้งค่าต่างๆ
- **Mini Mode (`Alt + M`):** ย่อหน้าต่างเป็นแถบแนวนอนขนาดเล็กมุมจอ แสดงเฉพาะ **นาฬิกา + CPU% + GPU%/°C** และ badge `[BOOST]` / `[AFK ...]` เพื่อบังหน้าจอน้อยที่สุด
- **Hardware Monitor & Auto-Save Notes:**
  - ดึงค่า **เวลา (`HH:MM:SS`)**, **CPU (%)**, **RAM (GB)** และ **NVIDIA GPU (% / °C)** ผ่าน Background Thread
  - หากเครื่องไม่มีการ์ดจอ NVIDIA หรือโหลดไดรเวอร์ NVML ไม่ได้ จะแสดง `GPU N/A` โดยไม่ Crash
  - โน้ตกันลืม/สูตรเกมและการตั้งค่าทั้งหมดถูกบันทึกอัตโนมัติลงไฟล์ `overlay_config.json` **ข้างไฟล์ `.exe`**
- **Zero FPS Impact:** รีเฟรช UI แบบประหยัดทรัพยากร (1 วินาทีในโหมดปกติ, 5 วินาทีใน Locked AFK Ultra Eco Mode) ไม่ปั่นเฟรมแข่งกับตัวเกม
- **ป้องกันหน้าต่างหลุดนอกจอ:** ตรวจสอบพิกัดหน้าต่างเทียบกับพื้นที่หน้าจอจริง (`Virtual Screen Bounds`) ทั้งก่อนบันทึกและตอนโหลด เพื่อป้องกันพิกัด `[-32000, -32000]` หรือกรณีถอดจอเสริม

### Game Boost Mode (`Alt + G`)
ลดภาระของส่วนอื่นในเครื่องเพื่อให้เกมทำงานได้ลื่นขึ้น:
- **Windows Power Mode Boost:** สลับ Windows Power Overlay เป็น **Best Performance** (fallback เป็น Ultimate / High Performance Power Plan บนเครื่องที่ไม่มี Overlay API)
- **1ms High-Resolution Timer & Keep Awake:** เรียก `timeBeginPeriod(1)` และ `SetThreadExecutionState` เพื่อลดความคลาดเคลื่อนของ timer และกันหน้าจอดับระหว่างเล่น
- **Allowlist-only Background App Throttling:** ลด Priority (`BELOW_NORMAL_PRIORITY_CLASS`) และเปิด **Windows 11 EcoQoS** (`ProcessPowerThrottling`) ให้เฉพาะแอปเบื้องหลังที่ปลอดภัย เช่น เบราว์เซอร์, WebView2, Steam/Epic webhelper, OneDrive, Teams, Slack, VS Code ฯลฯ (สำหรับ `discord.exe` และ `spotify.exe` จะใช้ **Soft Throttle** ลดเฉพาะ Priority เพื่อรักษาคุณภาพเสียง)
- **Working Set RAM Trim:** คืน RAM ที่ไม่ได้ใช้งาน (`K32EmptyWorkingSet`) ของแอปเบื้องหลังใน Allowlist และตัว Overlay เองตอนเปิดโหมด
- **Eco Monitor Polling:** ชะลอการอ่านค่า CPU/RAM/GPU จากทุก `1s` เป็น `3s`
- **ตัวเลือกเชื่อมโหมด:** ผูกให้เปิด/ปิดพร้อม Locked Mode (`Alt + O`) หรือล็อกเมาส์อัตโนมัติเมื่อเปิด Boost ได้

### AFK Mode (`Alt + A`)
สำหรับออนเกมทิ้งไว้เพื่อให้เครื่องทำงานเบาลง ประหยัดไฟ เย็นลง และพัดลมเงียบลง:
- **Power Efficiency / Power Saver:** สลับ Windows Power Mode เป็น **Best Power Efficiency** (fallback เป็น Power Saver Plan)
- **CPU Max Cap (`30–95%`, ค่าเริ่มต้น `60%`):** จำกัดเพดาน `PROCTHROTTLEMAX` และลด `PROCTHROTTLEMIN` ก่อนอย่างปลอดภัย เพื่อลด boost spikes และความร้อน
- **Minimize Game Window:** ย่อหน้าต่างเกมผ่าน Window Message (`ShowWindowAsync(SW_MINIMIZE)`) โดย **ไม่เรียก `OpenProcess` กับตัวเกม** ช่วยลดโหลด GPU ลงอย่างมาก และกู้คืนหน้าต่าง (`SW_RESTORE`) เมื่อปิด AFK (รองรับทั้งเกมทั่วไปและ UWP/`ApplicationFrameWindow`)
- **Background Throttling + RAM Trim:** ลดโหลดและคืน RAM แอปเบื้องหลังชุดเดียวกับ Game Boost
- **Keep System Online:** กันเครื่องและเครือข่ายหลับ (`ES_SYSTEM_REQUIRED`) เพื่อให้ออนเกมต่อได้ โดยยังปล่อยให้หน้าจอดับเองได้
- **Turn Off Display (ตัวเลือกเสริม, ค่าเริ่มต้นปิด):** ปิดหน้าจออัตโนมัติหลังหน่วง `1.5s` (ยกเลิกได้ทันทีถ้าปิด AFK ก่อนครบเวลา)
- **Ultra Eco Monitor & Repaint (`5s`):** ลดรอบอ่านค่าเซ็นเซอร์เป็นทุก `5s` และลดรอบวาดหน้าต่างในโหมด Locked AFK เป็นทุก `5s`
- **AFK Elapsed Timer:** แสดงเวลาที่เปิดโหมดค้างไว้ (`[AFK HH:MM:SS]` ใน Full Mode และ `[AFK 45s / 12m / 1h05m]` ใน Mini Mode)
- **Crash Recovery:** บันทึกสถานะเดิมของ CPU Cap และ Power Mode ไว้ใน `overlay_config.json` (`pending_cpu_power_restore`, `pending_power_mode_restore`) เพื่อคืนค่าเดิมให้อัตโนมัติในการเปิดแอปครั้งถัดไปหากรอบก่อนปิดผิดปกติ

### ความปลอดภัย Anti-Cheat และการคืนค่าอัตโนมัติ
- **ไม่ทำ DLL Injection** และไม่แตะ Memory ของเกม
- **Allowlist-only `OpenProcess`:** โปรเซสที่ไม่รู้จักรวมถึงตัวเกมจะไม่ถูกเปิด handle เลย
- **Hard Denylist:** ป้องกันโปรเซสระบบ เสียง Overlay และ Anti-Cheat (เช่น `vgc.exe`, `beservice.exe`, `faceit*`, `dwm.exe`, `audiodg.exe`, `game_overlay.exe` และคำสำคัญอย่าง `anticheat`, `battleye`, `vanguard`, `ricochet`, `punkbuster`) เสมอ แม้ผู้ใช้จะเพิ่มชื่อลงใน `custom_bg_apps`
- ข้าม PID `0`, `4`, PID ของตัวเอง และหน้าต่างที่กำลังโฟกัสอยู่
- ตรวจสอบ `GetProcessTimes` creation time ก่อนคืนค่าโปรเซสทุกตัว เพื่อป้องกันการไปแก้โปรเซสที่นำ PID กลับมาใช้ใหม่
- คืนค่า Windows และโปรเซสที่ถูกปรับทั้งหมดอัตโนมัติเมื่อปิดโหมด กดปุ่ม `X` หรือออกจากแอป (`on_exit` / `Drop`)

---

## ความต้องการของระบบ (Requirements)

- **OS:** Windows 10 หรือ Windows 11 (64-bit)
- **การตั้งค่าเกมที่แนะนำ:** **Borderless Windowed** หรือ **Windowed Fullscreen** (Overlay จะไม่ลอยทับ Exclusive Fullscreen)
- **เครื่องมือสำหรับ Build จาก Source:**
  - [Rust](https://rustup.rs/) (รองรับ Edition 2021 ขึ้นไป)
  - Visual Studio C++ Build Tools (เลือก workload *Desktop development with C++* / MSVC)

---

## วิธีติดตั้งและ Build

```powershell
# 1. Clone โปรเจกต์
git clone https://github.com/TanatZz/Game_Overlay.git
cd Game_Overlay

# 2. Build เวอร์ชัน Release (ปรับแต่งขนาดและประสิทธิภาพแล้ว)
cargo build --release
```

หลัง Build เสร็จจะได้ไฟล์โปรแกรมที่:

```text
target\release\game_overlay.exe
```

สามารถก๊อปปี้ไฟล์ `game_overlay.exe` ไปวางไว้ที่โฟลเดอร์ใดก็ได้แล้วดับเบิลคลิกเปิดใช้งานได้เลย (ไฟล์ `overlay_config.json` จะถูกสร้างไว้ในโฟลเดอร์เดียวกับ `.exe` อัตโนมัติ)

### คำสั่งสำหรับนักพัฒนา / ทดสอบ

```powershell
# รันโหมด Debug
cargo run

# รัน Unit Tests
cargo test

# ตรวจสอบโค้ดและ Lint อย่างเข้มงวด
cargo clippy --all-targets -- -D warnings
```

---

## วิธีใช้งาน (Usage Guide)

### คีย์ลัดที่ใช้ได้แม้อยู่ในเกม (Global Hotkeys)

| ปุ่มลัด | คำสั่ง | รายละเอียด |
| --- | --- | --- |
| `Alt + O` | **Lock / Unlock** | เปิด/ปิด Click-Through เพื่อเล่นเกมหรือกลับมาแก้ไข |
| `Alt + M` | **Mini / Full Mode** | ย่อ/ขยายหน้าต่างระหว่างแถบมุมจอและหน้าต่างเต็ม |
| `Alt + G` | **Game Boost Mode** | เปิด/ปิด โหมดเร่งประสิทธิภาพขณะเล่นเกม |
| `Alt + A` | **AFK Mode** | เปิด/ปิด โหมดประหยัดไฟและลดความร้อนตอนออนเกมทิ้งไว้ |

> หมายเหตุ: **Game Boost** และ **AFK Mode** จะสลับกันอัตโนมัติ (ไม่สามารถเปิดซ้อนพร้อมกันได้) และระหว่างเปิด AFK อยู่ การกด `Alt + O` จะไม่ไปตัดโหมด AFK

### ปุ่มและการควบคุมในโหมดแก้ไข (Interactive Mode)

- **แถบสถานะด้านบน:** แสดงเวลา, CPU, RAM, GPU และ badge `[BOOST]` / `[AFK ...]` — **คลิกลาก**เพื่อย้ายตำแหน่งหน้าต่างได้ (ใน Mini Mode ลากที่แถบข้อความด้านซ้าย)
- **`Opacity`:** สไลเดอร์ปรับความโปร่งแสงของพื้นหลัง
- **`Boost`:** เปิด/ปิด Game Boost Mode (`Alt + G`)
- **`AFK`:** เปิด/ปิด AFK Mode (`Alt + A`)
- **`Opts`:** เปิด/ปิดการ์ดตั้งค่า (เลื่อน Scroll ได้) แยกเป็น 2 แท็บ:
  - **`Boost (Alt+G)`:** เลือกเปิด/ปิด Power Boost, Throttle แอปเบื้องหลัง, Trim RAM, 1ms Timer & กันจอดับ, Eco Monitor 3s, ผูกกับ Lock (`Alt+O`) และ Auto-Lock
  - **`AFK (Alt+A)`:** เลือกเปิด/ปิด Power Efficiency, เพดาน CPU (`30–95%`), ย่อหน้าต่างเกม, Throttle + Trim แอปเบื้องหลัง, กันเครื่องหลับ, ปิดหน้าจออัตโนมัติ (หน่วง `1.5s`) และ Ultra Eco Monitor 5s
- **`Mini` / `Full`:** สลับโหมดหน้าต่างเล็ก/เต็ม (`Alt + M`)
- **`Lock`:** เข้าสู่โหมดเล่นเกม Click-Through (`Alt + O`)
- **`_`:** ซ่อนหน้าต่าง Overlay ลงถาดไอคอนมุมขวาล่าง (**ระบบ, Hotkey, Monitor, Boost และ AFK ยังทำงานอยู่**)
- **`X`:** คืนค่า Windows ทั้งหมด ลบไอคอนออกจาก System Tray บันทึกการตั้งค่า และปิดโปรแกรม
- **มุมขวาล่าง `◢`:** ลากเพื่อปรับขนาดหน้าต่างใน Full Mode

### การใช้งานผ่าน System Tray (ไอคอนที่ซ่อนมุมขวาล่าง)

- **คลิกซ้าย** ที่ไอคอน `Game Overlay` เพื่อซ่อน / แสดงหน้าต่าง Overlay
- **คลิกขวา** เพื่อเปิดเมนูควบคุมทั้งหมด: ซ่อน/แสดงหน้าต่าง, เปิดโหมดแก้ไข (`Unlock`), `Alt+O` Lock, `Alt+M` Mini, `Alt+G` Boost, `Alt+A` AFK และออกจากโปรแกรม (`Exit`)

### ตัวอย่างการใช้งานจริง

1. **ก่อนเริ่มเล่นเกม:** เปิด `game_overlay.exe` → ตั้งค่าเกมเป็น Borderless Windowed → ลาก Overlay ไปมุมที่ถนัด → จดโน้ตที่ต้องการ → กด **`Alt + G`** (เปิด Boost) และ **`Alt + O`** (ล็อก Click-Through) → หากอยากบังจอน้อยลงกด **`Alt + M`**
2. **ตอนลุกไปทำอย่างอื่น (AFK):** ขณะอยู่ในเกมกด **`Alt + A`** (หรือกดปุ่ม `AFK` บน Overlay) ระบบจะย่อหน้าต่างเกม ลดไฟ/เพดาน CPU และเริ่มจับเวลา AFK → พอกลับมากด **`Alt + A`** อีกครั้งเพื่อคืนหน้าต่างเกมและค่าพลังงานเดิมทั้งหมด

### เพิ่มแอปเบื้องหลังเองใน `overlay_config.json`

หากมีแอปเบื้องหลังเพิ่มเติมที่อยากให้ถูก Throttle ในโหมด Boost/AFK สามารถเปิดไฟล์ `overlay_config.json` ข้างไฟล์ `.exe` แล้วเพิ่มชื่อไฟล์ `.exe` ลงใน `game_mode.custom_bg_apps` ได้ (โปรแกรมจะข้ามโปรเซสระบบและ Anti-Cheat ให้อัตโนมัติ):

```json
"game_mode": {
  "custom_bg_apps": ["my_background_app.exe"]
}
```

---

## โครงสร้างโปรเจกต์

```text
Game_Overlay/
├── Cargo.toml        # ข้อมูลโปรเจกต์, dependencies และ release profile
├── Cargo.lock        # ล็อกเวอร์ชัน dependency สำหรับการ build ซ้ำ
├── .gitignore        # ยกเว้น target/ และ overlay_config.json ส่วนตัว
└── src/
    ├── main.rs       # ตั้งค่า Viewport, ลงทะเบียน Global Hotkeys และเริ่มแอป
    ├── app.rs        # UI (Full / Mini Mode), แท็บตั้งค่า Boost/AFK, Click-Through และ Crash Recovery
    ├── config.rs     # โหลด/บันทึก overlay_config.json, ค่า Default และการตรวจสอบพิกัดหน้าจอ
    ├── monitor.rs    # Background thread ดึงค่า CPU/RAM/GPU (1s ปกติ / 3s Boost / 5s AFK)
    ├── tray.rs       # System Tray icon (Hidden Icons), เมนูคลิกขวา และซ่อนจาก Taskbar
    └── game_mode.rs  # Game Boost & AFK engine, Allowlist/Denylist, RAII handle และคืนค่าอัตโนมัติ
```

---

## ข้อควรทราบ

- ตัวเลือกบางอย่างใน AFK Mode (เช่น การเขียนค่า `PROCTHROTTLEMAX` / `PROCTHROTTLEMIN` หรือบาง Power Plan) ขึ้นอยู่กับสิทธิ์ผู้ใช้และนโยบายพลังงานของ Windows/OEM หากไม่สามารถปรับค่าใดได้ โปรแกรมจะข้ามเฉพาะส่วนนั้นอย่างปลอดภัยและไม่ Crash
- แอปนี้ออกแบบมาให้เป็นเครื่องมือช่วยจัดการภายนอก (External Utility) ไม่รับประกันความเข้ากันได้กับโหมด Exclusive Fullscreen ของเกมรุ่นเก่า
