//! Realistic 100% synthetic car-community sandbox seeder (`boardwright dev seed --preset cars`).
//!
//! Designed so communities can preview Boardwright safely with real imported member logins
//! (`boardwright import smf --users-only`) alongside engaging, temporary automotive test content.
//! All seeded posts are authored strictly by disabled synthetic demo accounts—never real members.

use std::collections::HashMap;

use bw_bbcode::{RenderContext, render_bbcode, render_markdown};
use bw_core::types::{BoardId, CategoryId};
use chrono::{Duration, Utc};
use sqlx::PgPool;

use crate::error::DbError;
use crate::forum::ForumRepo;
use crate::seed::SeedSummary;

struct CarPostSpec<'a> {
    author: &'a str,
    body: &'a str,
    is_bbcode: bool,
    threadmark: Option<(&'a str, &'a str)>,
    is_solution: bool,
}

struct CarPollSpec<'a> {
    question: &'a str,
    choices: &'a [&'a str],
    max_votes: i16,
    change_vote: bool,
}

struct CarTopicSpec<'a> {
    board_slug: &'a str,
    title: &'a str,
    slug: &'a str,
    prefix_slug: Option<&'a str>,
    tags: &'a [&'a str],
    is_sticky: bool,
    poll: Option<CarPollSpec<'a>>,
    posts: &'a [CarPostSpec<'a>],
}

const DEMO_USERS: &[(&str, &str, i64, &str)] = &[
    ("apex_pitcrew", "Boardwright Bot", 1, "Sandbox Host"),
    ("wrench_mike", "Wrench Mike", 0, "Torque Spec Enthusiast"),
    ("track_elena", "Track Elena", 0, "HPDE Instructor"),
    ("classic_ray", "Classic Ray", 0, "Carburetor Whisperer"),
    ("jdm_kenji", "JDM Kenji", 0, "90s Import Collector"),
    ("ev_sam", "EV Sam", 0, "Kilowatt Commuter"),
    ("detail_nina", "Detail Nina", 0, "Two-Bucket Purist"),
];

const CAR_PREFIXES: &[(&str, &str, &str, i32)] = &[
    ("Build Log", "build-log", "#2563eb", 10),
    ("DIY", "diy", "#059669", 20),
    ("Question", "question", "#d97706", 30),
    ("Review", "review", "#7c3aed", 40),
    ("Track Day", "track-day", "#dc2626", 50),
    ("Poll", "poll", "#0891b2", 60),
];

const CAR_TOPICS: &[CarTopicSpec<'static>] = &[
    CarTopicSpec {
        board_slug: "welcome-beta",
        title: "Welcome to the Boardwright Beta Preview — Feature Test Checklist",
        slug: "welcome-beta-preview-checklist",
        prefix_slug: None,
        tags: &["beta-feedback"],
        is_sticky: true,
        poll: None,
        posts: &[
            CarPostSpec {
                author: "apex_pitcrew",
                is_bbcode: false,
                threadmark: None,
                is_solution: false,
                body: "Welcome to the **Boardwright beta sandbox**! You are logged in with your real account, while all the car-themed boards and discussions here are temporary synthetic content so you can kick the tires freely.\n\n### Things Worth Trying Out\n- **Themes & Dark Mode:** Toggle Light/Dark in the header or switch to the `retro-bbs` Amber/Green CRT theme under **Settings**.\n- **Command Palette:** Press `Ctrl+K` (or `/` outside text inputs) to jump to boards, search, or tools; press `j`/`k` inside threads to step between posts.\n- **Quoting & Composer:** Highlight text in any post to quick-quote, stack **Multi-Quotes** across pages, paste screenshots directly from your clipboard (EXIF/GPS stripped automatically), or toggle between **Markdown** and classic **BBCode**.\n- **Threadmarks & Reader Mode:** Open the *1994 Mazda Miata NA Track Build* thread in **Build Logs** and click **Reader Mode** to jump straight through build chapters.\n- **Power Search:** Try operators like `has:attachment`, `is:solved`, `author:wrench_mike`, or `tag:miata`.\n- **Polls, Reactions, Bookmarks & PMs:** Vote in the starter polls, react to posts, bookmark favorites, or test private messages.\n\nDrop any bugs, layout quirks (desktop or mobile), or feature wishes in the feedback thread below!",
            },
            CarPostSpec {
                author: "wrench_mike",
                is_bbcode: true,
                threadmark: None,
                is_solution: false,
                body: "[b]Quick tip for longtime BBCode users:[/b] Classic tags like [i]italics[/i], [color=teal]colors[/color], [spoiler=Hidden Spec]1994 NA8 Miata curb weight: 2,293 lbs[/spoiler], and [quote author=Boardwright Bot]toggle between Markdown and classic BBCode[/quote] all render natively right alongside Markdown posts.",
            },
        ],
    },
    CarTopicSpec {
        board_slug: "welcome-beta",
        title: "Beta Feedback & Bug Reports — Share Your Impressions Here",
        slug: "beta-feedback-and-bug-reports",
        prefix_slug: Some("question"),
        tags: &["beta-feedback"],
        is_sticky: false,
        poll: None,
        posts: &[
            CarPostSpec {
                author: "apex_pitcrew",
                is_bbcode: false,
                threadmark: None,
                is_solution: false,
                body: "Reply to this thread with anything you notice while testing:\n\n1. Did your login (and 2FA, if enabled) work smoothly on the first try?\n2. How does the layout feel on your phone vs. desktop monitor?\n3. Anything missing from your daily forum workflow (unread tracking, quoting, PMs, notifications, search)?",
            },
            CarPostSpec {
                author: "detail_nina",
                is_bbcode: false,
                threadmark: None,
                is_solution: false,
                body: "Mobile view collapsed the author column cleanly into a compact top bar with zero horizontal scrolling. Also really liking the compact density on desktop—feels crisp and fast.",
            },
        ],
    },
    CarTopicSpec {
        board_slug: "general-car-talk",
        title: "Best Weekend Driver Under $30,000 in 2026?",
        slug: "best-weekend-driver-under-30k",
        prefix_slug: Some("poll"),
        tags: &["miata", "porsche", "mustang", "poll"],
        is_sticky: false,
        poll: Some(CarPollSpec {
            question: "If you had $30,000 strictly for a fun weekend car, which are you parking in your garage?",
            choices: &[
                "Mazda MX-5 Miata (ND2/ND3)",
                "Porsche Boxster / Cayman (987.2)",
                "Ford Mustang GT (S550 6-speed)",
                "Toyota GR86 / Subaru BRZ",
                "Honda S2000 (AP1/AP2)",
                "Classic 1960s/70s Muscle Project",
            ],
            max_votes: 1,
            change_vote: true,
        }),
        posts: &[
            CarPostSpec {
                author: "track_elena",
                is_bbcode: false,
                threadmark: None,
                is_solution: false,
                body: "Settle the eternal garage debate: $30k budget, purely for Sunday backroads, cars & coffee, and the occasional autocross or track day. Maintenance costs count!\n\nVote in the poll above and make your case below.",
            },
            CarPostSpec {
                author: "jdm_kenji",
                is_bbcode: false,
                threadmark: None,
                is_solution: false,
                body: "ND2 Miata Club with the Brembo/BBS package is practically unbeatable on consumables. Tires and brake pads cost half what a heavier V8 coupe eats, and you can ring out 2nd and 3rd gear on a canyon road without risking your license.",
            },
            CarPostSpec {
                author: "classic_ray",
                is_bbcode: false,
                threadmark: None,
                is_solution: false,
                body: "Counterpoint: nothing puts a grin on your face quite like a Coyote V8 or an old small-block with a good exhaust note at 4,500 RPM. A clean 987.2 Cayman is my dark-horse pick though—hydraulic steering and flat-six wail.",
            },
        ],
    },
    CarTopicSpec {
        board_slug: "general-car-talk",
        title: "Ideal Transmission for a Fun Enthusiast Car?",
        slug: "ideal-transmission-fun-car",
        prefix_slug: Some("poll"),
        tags: &["poll", "track-day"],
        is_sticky: false,
        poll: Some(CarPollSpec {
            question: "Which gearbox belongs in your ideal weekend machine?",
            choices: &[
                "Classic 6-speed manual (three pedals forever)",
                "Fast dual-clutch (PDK / DCT)",
                "Modern 8-speed automatic (ZF8)",
                "Single-speed EV direct drive (instant torque)",
            ],
            max_votes: 1,
            change_vote: true,
        }),
        posts: &[
            CarPostSpec {
                author: "ev_sam",
                is_bbcode: false,
                threadmark: None,
                is_solution: false,
                body: "Curious where everyone lands these days. I daily an EV and love zero-drama instant torque in traffic, yet I still miss rowing gears on an open mountain pass.",
            },
            CarPostSpec {
                author: "track_elena",
                is_bbcode: false,
                threadmark: None,
                is_solution: false,
                body: "For pure lap times, PDK wins every time. For sheer engagement when you are not chasing a tenth of a second, three pedals and heel-toe downshifts still own my heart.",
            },
        ],
    },
    CarTopicSpec {
        board_slug: "coffee-off-topic",
        title: "Favorite Scenic Driving Roads You've Actually Driven",
        slug: "favorite-scenic-driving-roads",
        prefix_slug: None,
        tags: &["miata", "porsche"],
        is_sticky: false,
        poll: None,
        posts: &[
            CarPostSpec {
                author: "classic_ray",
                is_bbcode: false,
                threadmark: None,
                is_solution: false,
                body: "Drop your top road-trip routes—mountain passes, coastal highways, or hidden local loops. Blue Ridge Parkway at sunrise in October is hard to beat when the traffic is still asleep.",
            },
            CarPostSpec {
                author: "detail_nina",
                is_bbcode: false,
                threadmark: None,
                is_solution: false,
                body: "Beartooth Highway (US-212) between Montana and Wyoming. Just bring a light jacket and fresh brake fluid for the descent!",
            },
        ],
    },
    CarTopicSpec {
        board_slug: "build-logs",
        title: "1994 Mazda Miata NA Track Build — Full Restoration & Shakedown Log",
        slug: "1994-mazda-miata-na-track-build",
        prefix_slug: Some("build-log"),
        tags: &["miata", "track-day", "diy"],
        is_sticky: true,
        poll: None,
        posts: &[
            CarPostSpec {
                author: "track_elena",
                is_bbcode: false,
                threadmark: Some(("Chapter 1: Baseline & Teardown", "Build Milestone")),
                is_solution: false,
                body: "Picked up a mostly rust-free **1994 Montego Blue NA8** with 148,000 miles and a Torsen limited-slip differential. Goal: reliable dual-duty HPDE car that can still drive two hours to the track with the A/C working.\n\n### Baseline Inspection\n- Compression: `185 / 182 / 184 / 185 psi` across all four cylinders\n- Radiator plastic end-tank turned olive-brown (immediate replacement!)\n- Shifter turret boots completely shredded\n\n*(Tip: Use the **Threadmarks** jump bar or **Reader Mode** to step straight through the major build chapters.)*",
            },
            CarPostSpec {
                author: "wrench_mike",
                is_bbcode: false,
                threadmark: None,
                is_solution: false,
                body: "Great compression numbers for 148k! Definitely do the shifter rebuild kit with a brass bushing while the center console is out—transforms the shift feel.",
            },
            CarPostSpec {
                author: "track_elena",
                is_bbcode: false,
                threadmark: Some(("Chapter 2: Suspension & Roll Bar", "Build Milestone")),
                is_solution: false,
                body: "Installed a bolt-in 4-point roll bar with backing plates, fresh rubber control-arm bushings, and coilovers set to `550 lb/in` front / `350 lb/in` rear.\n\nAlignment targets for mixed street + HPDE:\n```text\nFront Camber: -2.4 deg | Caster: +4.8 deg | Toe: 0.00\"\nRear Camber:  -2.0 deg | Toe: +1/16\" total in\n```",
            },
            CarPostSpec {
                author: "jdm_kenji",
                is_bbcode: false,
                threadmark: None,
                is_solution: false,
                body: "Those alignment specs are spot-on for 200TW tires. Did you swap to 15x8 wheels or stay on 15x7?",
            },
            CarPostSpec {
                author: "track_elena",
                is_bbcode: false,
                threadmark: Some(("Chapter 3: Cooling & Brakes", "Build Milestone")),
                is_solution: false,
                body: "Went with flow-formed `15x8 +28` wheels wrapped in `205/50R15` endurance 200TW tires. Under the hood: 36mm aluminum crossflow radiator, coolant reroute kit, braided stainless brake lines, high-temp DOT 4 fluid, and track-rated pads up front.",
            },
            CarPostSpec {
                author: "track_elena",
                is_bbcode: false,
                threadmark: Some(("Chapter 4: First Track Shakedown", "Build Milestone")),
                is_solution: false,
                body: "Four 20-minute sessions in 86°F ambient heat—water temp never climbed past **202°F**, pedal stayed rock-solid from lap 1 to checker, and the car drove home comfortably with the cruise control set. Calling Phase 1 a complete success!",
            },
        ],
    },
    CarTopicSpec {
        board_slug: "classic-muscle",
        title: "Restoring a 1969 Camaro SS 350 — Keep Original Carb or Swap to EFI?",
        slug: "1969-camaro-ss-carb-vs-efi",
        prefix_slug: Some("question"),
        tags: &["mustang", "diy"],
        is_sticky: false,
        poll: None,
        posts: &[
            CarPostSpec {
                author: "classic_ray",
                is_bbcode: false,
                threadmark: None,
                is_solution: false,
                body: "Helping a neighbor sort out a numbers-matching '69 Camaro 350. It currently has a tired Quadrajet that needs a full rebuild. Would you send the Quadrajet to a specialist to keep the factory look, or bolt on a self-learning throttle-body EFI kit for effortless cold starts?",
            },
            CarPostSpec {
                author: "wrench_mike",
                is_bbcode: false,
                threadmark: None,
                is_solution: false,
                body: "If it's numbers-matching, keep the Quadrajet! A properly bushed and jetted Q-jet starts crisp, gets surprisingly good highway mileage on those tiny primaries, and never leaves you chasing an EMI noise glitch from an ignition wire routed too close to an ECU harness.",
            },
        ],
    },
    CarTopicSpec {
        board_slug: "jdm-euro-imports",
        title: "Why 1990s Japanese Sports Cars Still Feel So Special",
        slug: "why-90s-jdm-sports-cars-feel-special",
        prefix_slug: Some("review"),
        tags: &["jdm", "miata"],
        is_sticky: false,
        poll: None,
        posts: &[
            CarPostSpec {
                author: "jdm_kenji",
                is_bbcode: true,
                threadmark: None,
                is_solution: false,
                body: "[b]Visibility, low beltlines, and mechanical feedback.[/b] Every time I hop out of a modern crossover and into a 90s Honda, Mazda, or Nissan coupe, the thin A-pillars and direct steering feel like a breath of fresh air.\n\n[list][*]Sub-2,800 lb curb weights[*]Hydraulic steering racks you can read road texture through[*]Analog gauges you can glance at in 0.2 seconds[/list]",
            },
            CarPostSpec {
                author: "track_elena",
                is_bbcode: false,
                threadmark: None,
                is_solution: false,
                body: "Thin A-pillars alone make mountain switchbacks twice as enjoyable—you can actually see the apex without leaning around a massive airbag pillar.",
            },
        ],
    },
    CarTopicSpec {
        board_slug: "evs-hybrids",
        title: "One Year of Home Level 2 Charging & 1,200-Mile EV Road Trip Notes",
        slug: "one-year-home-l2-charging-road-trip",
        prefix_slug: Some("review"),
        tags: &["ev-charging"],
        is_sticky: false,
        poll: None,
        posts: &[
            CarPostSpec {
                author: "ev_sam",
                is_bbcode: false,
                threadmark: None,
                is_solution: false,
                body: "After 14,000 miles of daily driving plus two interstate trips:\n\n| Metric | Result |\n|---|---|\n| Home charger | Hardwired 48A EVSE on 60A breaker |\n| Average efficiency | 3.7 mi/kWh (summer), 3.1 mi/kWh (winter) |\n| Typical DC fast-charge stop | 18–22 minutes (15% → 80%) |\n| Maintenance spent | $35 cabin air filter + tire rotation |\n\nWaking up to an 80% battery every morning spoiled me faster than I expected.",
            },
            CarPostSpec {
                author: "classic_ray",
                is_bbcode: false,
                threadmark: None,
                is_solution: false,
                body: "Honestly an EV daily paired with a loud weekend classic might be the ultimate two-car garage combo.",
            },
        ],
    },
    CarTopicSpec {
        board_slug: "diy-wrenching",
        title: "Intermittent Rough Idle on Cold Start — Vacuum Leak or Dirty MAF?",
        slug: "intermittent-rough-idle-cold-start-maf",
        prefix_slug: Some("diy"),
        tags: &["diy"],
        is_sticky: false,
        poll: None,
        posts: &[
            CarPostSpec {
                author: "detail_nina",
                is_bbcode: false,
                threadmark: None,
                is_solution: false,
                body: "**Vehicle:** 2014 Subaru Outback 2.5i (112,000 miles)\n**Symptom:** Stumbles for ~20 seconds on cold mornings, then smooths out once warm. Short-term fuel trim sits at `+14%` at idle and drops to `+1%` at 2,500 RPM.\n\nNo check engine light yet. Where should I start looking?",
            },
            CarPostSpec {
                author: "wrench_mike",
                is_bbcode: false,
                threadmark: None,
                is_solution: true,
                body: "**Classic unmetered air (vacuum leak) signature!** When fuel trims are high positive at idle (`+14%`) and normalize at higher RPM (`+1%`), extra air is entering downstream of the MAF sensor where manifold vacuum is highest.\n\n### Diagnostic Steps\n1. Inspect the accordion intake boot between the MAF and throttle body—flex the underside pleats where hairline cracks hide.\n2. Check the PCV hose and brake booster vacuum line.\n3. If visual inspection looks clean, run a quick smoke test through the brake booster port.\n4. Only clean the MAF with dedicated MAF cleaner (never brake cleaner) once the leak is ruled out.",
            },
            CarPostSpec {
                author: "detail_nina",
                is_bbcode: false,
                threadmark: None,
                is_solution: false,
                body: "Nailed it! Found a 1-inch split right on the bottom crease of the intake boot. Swapped in a new OEM boot and cold-start fuel trims are right back to `±2%`. Marked your post as the accepted solution!",
            },
        ],
    },
    CarTopicSpec {
        board_slug: "diy-wrenching",
        title: "Must-Have Garage Tools That Actually Paid for Themselves",
        slug: "must-have-garage-tools-paid-for-themselves",
        prefix_slug: Some("diy"),
        tags: &["diy"],
        is_sticky: false,
        poll: None,
        posts: &[
            CarPostSpec {
                author: "wrench_mike",
                is_bbcode: false,
                threadmark: None,
                is_solution: false,
                body: "Top five tools in my home shop that immediately paid for themselves:\n\n1. **Mid-torque cordless 1/2\" impact wrench** — lug nuts and seized suspension bolts in seconds\n2. **Pressure brake bleeder** — solo one-person brake flushes with zero air bubbles\n3. **Bidirectional OBD-II scanner** — reads ABS/airbag modules and live fuel trims\n4. **Long-reach low-profile floor jack + 4 proper jack stands**\n5. **Split-beam torque wrench** — never needs dialing back to zero after use",
            },
            CarPostSpec {
                author: "jdm_kenji",
                is_bbcode: false,
                threadmark: None,
                is_solution: false,
                body: "Adding a magnetic parts tray and a decent rechargeable LED under-hood light bar. Being able to actually *see* that dropped 10mm socket saves half the job!",
            },
        ],
    },
    CarTopicSpec {
        board_slug: "track-motorsport",
        title: "First HPDE Track Day Prep Checklist for Beginners",
        slug: "first-hpde-track-day-prep-checklist",
        prefix_slug: Some("track-day"),
        tags: &["track-day", "miata", "porsche"],
        is_sticky: false,
        poll: None,
        posts: &[CarPostSpec {
            author: "track_elena",
            is_bbcode: false,
            threadmark: None,
            is_solution: false,
            body: "You don't need sticky slicks or a stripped interior for your first track day—you just need a **safe, well-maintained street car**:\n\n- **Fresh DOT 4 high-temp brake fluid** (flush within 30 days of the event)\n- **At least 50% brake pad thickness** remaining\n- **Torque lug nuts** to spec (cold) and check tire pressures after every session\n- **Empty the cabin & trunk** completely (floor mats too!)\n- **Hydrate** and listen to your instructor—smooth inputs beat late braking every time.",
        }],
    },
    CarTopicSpec {
        board_slug: "detailing-audio",
        title: "Two-Bucket Wash vs. Rinseless Wash for Winter Apartment Living",
        slug: "two-bucket-vs-rinseless-wash-winter",
        prefix_slug: Some("review"),
        tags: &["detailing"],
        is_sticky: false,
        poll: None,
        posts: &[
            CarPostSpec {
                author: "detail_nina",
                is_bbcode: false,
                threadmark: None,
                is_solution: false,
                body: "If your hose spigot is shut off for winter, a polymer rinseless wash + a stack of plush edgeless microfiber towels (Garry Dean method) keeps salt off your clearcoat in 20 minutes inside a closed garage with just 2 gallons of warm water.\n\nJust pre-rinse heavy mud/slush at a coin-op bay first before touching the paint.",
            },
            CarPostSpec {
                author: "ev_sam",
                is_bbcode: false,
                threadmark: None,
                is_solution: false,
                body: "Switched to rinseless two winters ago—zero frozen driveway ice sheets and my dark paint actually has *fewer* swirl marks than before.",
            },
        ],
    },
    CarTopicSpec {
        board_slug: "staff-paddock",
        title: "Staff Sandbox Notes — Moderation & Admin Tools Check",
        slug: "staff-sandbox-moderation-notes",
        prefix_slug: None,
        tags: &["beta-feedback"],
        is_sticky: true,
        poll: None,
        posts: &[CarPostSpec {
            author: "apex_pitcrew",
            is_bbcode: false,
            threadmark: None,
            is_solution: false,
            body: "This board uses the **Staff Only** permission profile so regular members cannot see it in the board index, `/recent`, `/unread`, or `/search`. Staff can use it to test inline moderation (lock, sticky, split, merge, move, soft-delete/restore, reply bans, reports, and `/mod/audit`).",
        }],
    },
];

/// Populates a realistic 100% synthetic car-enthusiast sandbox while preserving any
/// real imported users/groups/passwords untouched.
pub async fn seed_cars_sandbox(pool: &PgPool) -> Result<SeedSummary, DbError> {
    // 1. Set sandbox site branding (leave site.allow_guest_access untouched so Private Forum Mode stays respected).
    sqlx::query(
        "INSERT INTO settings (key, value)
         VALUES
             ('site.name', '\"Apex & Wrench — Beta Sandbox\"'::jsonb),
             ('registration.mode', '\"closed\"'::jsonb)
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, updated_at = NOW()",
    )
    .execute(pool)
    .await?;

    // 2. Ensure synthetic demo authors exist (disabled login, never touching real imported members).
    let mut author_map: HashMap<String, (i64, String)> = HashMap::new();
    for &(username, display_name, group_id, title) in DEMO_USERS {
        let existing: Option<(i64, String)> =
            sqlx::query_as("SELECT id, display_name FROM users WHERE LOWER(username) = LOWER($1)")
                .bind(username)
                .fetch_optional(pool)
                .await?;
        let (uid, dname) = if let Some((existing_id, _old_name)) = existing {
            let mut tx = pool.begin().await?;
            sqlx::query(
                "UPDATE users
                 SET display_name = $2, is_bot = TRUE, updated_at = NOW()
                 WHERE id = $1",
            )
            .bind(existing_id)
            .bind(display_name)
            .execute(&mut *tx)
            .await?;
            sqlx::query("UPDATE topics SET author_name_snapshot = $2 WHERE author_id = $1")
                .bind(existing_id)
                .bind(display_name)
                .execute(&mut *tx)
                .await?;
            sqlx::query("UPDATE posts SET author_name_snapshot = $2 WHERE author_id = $1")
                .bind(existing_id)
                .bind(display_name)
                .execute(&mut *tx)
                .await?;
            sqlx::query("UPDATE staff_notes SET author_name_snapshot = $2 WHERE author_id = $1")
                .bind(existing_id)
                .bind(display_name)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            (existing_id, display_name.to_string())
        } else {
            sqlx::query_as(
                "INSERT INTO users (
                    username, display_name, email, password_hash, password_scheme,
                    status, primary_group_id, custom_title, is_bot
                 )
                 VALUES ($1, $2, $3, '', 'disabled', 'active', $4, $5, TRUE)
                 RETURNING id, display_name",
            )
            .bind(username)
            .bind(display_name)
            .bind(format!("{username}@sandbox.example.invalid"))
            .bind(group_id)
            .bind(title)
            .fetch_one(pool)
            .await?
        };
        author_map.insert(username.to_string(), (uid, dname));
    }

    // 3. Ensure Default permission profile (id=1) and global permissions allow all non-banned member groups.
    let eligible_groups: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM groups WHERE id >= 0 AND LOWER(name) NOT LIKE '%ban%' ORDER BY id ASC",
    )
    .fetch_all(pool)
    .await?;

    let member_board_perms = [
        "board.view",
        "topic.create",
        "topic.create_poll",
        "post.reply",
        "post.edit_own",
        "post.delete_own",
        "post.bypass_approval",
        "topic.lock_own",
        "attachment.view_inline",
        "attachment.download",
        "attachment.upload",
        "poll.vote",
        "post.report",
    ];
    let member_global_perms = [
        "members.view",
        "search.use",
        "pm.use",
        "pm.add_participants",
    ];

    for gid in &eligible_groups {
        for key in member_board_perms {
            sqlx::query(
                "INSERT INTO board_permissions (profile_id, group_id, permission_key, effect)
                 VALUES (1, $1, $2, 'allow')
                 ON CONFLICT (profile_id, group_id, permission_key) DO NOTHING",
            )
            .bind(*gid)
            .bind(key)
            .execute(pool)
            .await?;
        }
        for key in member_global_perms {
            sqlx::query(
                "INSERT INTO global_permissions (group_id, permission_key, effect)
                 VALUES ($1, $2, 'allow')
                 ON CONFLICT (group_id, permission_key) DO NOTHING",
            )
            .bind(*gid)
            .bind(key)
            .execute(pool)
            .await?;
        }
    }

    // Ensure Staff Only permission profile exists.
    let staff_profile_id: i64 = match sqlx::query_scalar::<_, i64>(
        "SELECT id FROM permission_profiles WHERE name = 'Staff Only' LIMIT 1",
    )
    .fetch_optional(pool)
    .await?
    {
        Some(id) => id,
        None => {
            sqlx::query_scalar(
                "INSERT INTO permission_profiles (name, is_system) VALUES ('Staff Only', FALSE) RETURNING id",
            )
            .fetch_one(pool)
            .await?
        }
    };
    sqlx::query(
        "INSERT INTO board_permissions (profile_id, group_id, permission_key, effect)
         VALUES
             ($1, -1, 'board.view', 'deny'),
             ($1, 0, 'board.view', 'deny'),
             ($1, 2, 'board.view', 'allow'),
             ($1, 2, 'topic.create', 'allow'),
             ($1, 2, 'post.reply', 'allow')
         ON CONFLICT (profile_id, group_id, permission_key) DO NOTHING",
    )
    .bind(staff_profile_id)
    .execute(pool)
    .await?;

    // 4. Skip taxonomy & content creation if boards already exist.
    let existing_boards: Vec<i64> = sqlx::query_scalar("SELECT id FROM boards ORDER BY id ASC")
        .fetch_all(pool)
        .await?;
    if !existing_boards.is_empty() {
        let cat_cnt: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM categories")
            .fetch_one(pool)
            .await?;
        let topic_cnt: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM topics")
            .fetch_one(pool)
            .await?;
        let post_cnt: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM posts")
            .fetch_one(pool)
            .await?;
        return Ok(SeedSummary {
            categories_created: usize::try_from(cat_cnt.max(0)).unwrap_or(0),
            boards_created: existing_boards.len(),
            users_created: author_map.len(),
            topics_created: usize::try_from(topic_cnt.max(0)).unwrap_or(0),
            posts_created: usize::try_from(post_cnt.max(0)).unwrap_or(0),
            staff_board_id: BoardId(existing_boards.last().copied().unwrap_or(1)),
        });
    }

    // 5. Create automotive categories & boards.
    let c_pit = ForumRepo::create_category(pool, "Pit Lane & Beta Sandbox", "pit-lane", 10).await?;
    let c_garage = ForumRepo::create_category(pool, "Garage & Builds", "garage-builds", 20).await?;
    let c_tech =
        ForumRepo::create_category(pool, "Tech, Track & Car Care", "tech-track-care", 30).await?;
    let c_staff = ForumRepo::create_category(pool, "Staff Paddock", "staff-paddock", 40).await?;

    let mut board_by_slug: HashMap<&str, i64> = HashMap::new();

    let b_welcome = ForumRepo::create_board(
        pool,
        CategoryId(c_pit.id),
        None,
        1,
        "Welcome & Beta Feedback",
        "welcome-beta",
        "Start here! Feature checklists, theme feedback, and beta bug reports.",
        10,
        true,
    )
    .await?;
    board_by_slug.insert("welcome-beta", b_welcome.id);

    let b_general = ForumRepo::create_board(
        pool,
        CategoryId(c_pit.id),
        None,
        1,
        "General Car Talk",
        "general-car-talk",
        "Daily drivers, car buying debates, road trips, and automotive news.",
        20,
        true,
    )
    .await?;
    board_by_slug.insert("general-car-talk", b_general.id);

    let b_coffee = ForumRepo::create_board(
        pool,
        CategoryId(c_pit.id),
        Some(BoardId(b_general.id)),
        1,
        "Coffee & Off-Topic",
        "coffee-off-topic",
        "Scenic drives, garage coffee setups, and casual bench racing.",
        25,
        false,
    )
    .await?;
    board_by_slug.insert("coffee-off-topic", b_coffee.id);

    let b_builds = ForumRepo::create_board(
        pool,
        CategoryId(c_garage.id),
        None,
        1,
        "Build Logs & Restorations",
        "build-logs",
        "Multi-chapter project threads with Threadmarks & Reader Mode.",
        10,
        true,
    )
    .await?;
    board_by_slug.insert("build-logs", b_builds.id);

    let b_classic = ForumRepo::create_board(
        pool,
        CategoryId(c_garage.id),
        None,
        1,
        "Classic Muscle & Vintage",
        "classic-muscle",
        "Carburetors, chrome bumpers, restomods, and air-cooled legends.",
        20,
        true,
    )
    .await?;
    board_by_slug.insert("classic-muscle", b_classic.id);

    let b_jdm = ForumRepo::create_board(
        pool,
        CategoryId(c_garage.id),
        None,
        1,
        "JDM, Euro & Imports",
        "jdm-euro-imports",
        "90s Japanese icons, hot hatches, and European sport sedans & wagons.",
        30,
        true,
    )
    .await?;
    board_by_slug.insert("jdm-euro-imports", b_jdm.id);

    let b_ev = ForumRepo::create_board(
        pool,
        CategoryId(c_garage.id),
        None,
        1,
        "EVs, Hybrids & Charging",
        "evs-hybrids",
        "Home Level 2 setups, road-trip charging, battery longevity, and hybrids.",
        40,
        true,
    )
    .await?;
    board_by_slug.insert("evs-hybrids", b_ev.id);

    let b_diy = ForumRepo::create_board(
        pool,
        CategoryId(c_tech.id),
        None,
        1,
        "DIY Wrenching & Troubleshooting",
        "diy-wrenching",
        "Maintenance guides, tool talk, and Q&A troubleshooting with Accepted Solutions.",
        10,
        true,
    )
    .await?;
    board_by_slug.insert("diy-wrenching", b_diy.id);

    // Enable Q&A Accepted Solutions + Starter Topic Template on DIY Wrenching board.
    sqlx::query(
        "UPDATE boards
         SET enable_solutions = TRUE,
             topic_template = $2
         WHERE id = $1",
    )
    .bind(b_diy.id)
    .bind("**Vehicle (Year / Make / Model / Mileage):**\n\n**Symptom / Trouble Codes:**\n\n**What I've Checked So Far:**\n")
    .execute(pool)
    .await?;

    let b_track = ForumRepo::create_board(
        pool,
        CategoryId(c_tech.id),
        None,
        1,
        "Track Days & Motorsport",
        "track-motorsport",
        "HPDE prep, autocross, tires, brake compounds, and lap telemetry.",
        20,
        true,
    )
    .await?;
    board_by_slug.insert("track-motorsport", b_track.id);

    let b_detail = ForumRepo::create_board(
        pool,
        CategoryId(c_tech.id),
        None,
        1,
        "Detailing, Audio & Accessories",
        "detailing-audio",
        "Paint correction, washes, dashcams, and head-unit retrofits.",
        30,
        true,
    )
    .await?;
    board_by_slug.insert("detailing-audio", b_detail.id);

    let b_staff = ForumRepo::create_board(
        pool,
        CategoryId(c_staff.id),
        None,
        staff_profile_id,
        "Staff Lounge",
        "staff-paddock",
        "Private moderation & admin testing area (invisible to regular members).",
        10,
        false,
    )
    .await?;
    board_by_slug.insert("staff-paddock", b_staff.id);

    // 6. Seed Topic Prefixes & attach to public car boards.
    let mut prefix_by_slug: HashMap<&str, i64> = HashMap::new();
    for &(name, slug, color, sort_order) in CAR_PREFIXES {
        let pid: i64 = sqlx::query_scalar(
            "INSERT INTO topic_prefixes (name, slug, badge_color, sort_order)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (slug) DO UPDATE SET name = EXCLUDED.name
             RETURNING id",
        )
        .bind(name)
        .bind(slug)
        .bind(color)
        .bind(sort_order)
        .fetch_one(pool)
        .await?;
        prefix_by_slug.insert(slug, pid);
        for (&bslug, &bid) in &board_by_slug {
            if bslug != "staff-paddock" {
                sqlx::query(
                    "INSERT INTO board_topic_prefixes (board_id, prefix_id)
                     VALUES ($1, $2) ON CONFLICT DO NOTHING",
                )
                .bind(bid)
                .bind(pid)
                .execute(pool)
                .await?;
            }
        }
    }

    // 7. Site-wide Beta Sandbox Announcement Banner.
    let host_uid = author_map.get("apex_pitcrew").map(|(id, _)| *id);
    sqlx::query(
        "INSERT INTO announcements (board_id, title, body_html, variant, is_active, created_by)
         VALUES (
             NULL,
             'Beta Preview Sandbox (Temporary Car-Themed Test Data)',
             '<p>You are testing <strong>Boardwright</strong> using your real member login. All car topics, replies, and polls here are temporary sandbox content and will be wiped—feel free to post, reply, switch Light/Dark or Retro-BBS themes, press <code>Ctrl+K</code>, and test everything!</p>',
             'warning',
             TRUE,
             $1
         )",
    )
    .bind(host_uid)
    .execute(pool)
    .await?;

    // 8. Seed topics, polls, posts, threadmarks, solutions, and tags.
    let ctx = RenderContext::default();
    let now = Utc::now();
    let mut topics_created = 0usize;
    let mut posts_created = 0usize;

    for (t_idx, spec) in CAR_TOPICS.iter().enumerate() {
        let Some(&board_id) = board_by_slug.get(spec.board_slug) else {
            continue;
        };
        let Some(first_post) = spec.posts.first() else {
            continue;
        };
        let (op_uid, op_name) = author_map
            .get(first_post.author)
            .cloned()
            .unwrap_or((1, "Boardwright Bot".to_string()));
        let base_time =
            now - Duration::hours(i64::try_from((CAR_TOPICS.len() - t_idx) * 6).unwrap_or(6));
        let prefix_id = spec
            .prefix_slug
            .and_then(|s| prefix_by_slug.get(s).copied());

        // Optional poll
        let poll_id = if let Some(ref poll) = spec.poll {
            let pid: i64 = sqlx::query_scalar(
                "INSERT INTO polls (question, author_id, max_votes, change_vote, hide_results_mode)
                 VALUES ($1, $2, $3, $4, 'always_visible')
                 RETURNING id",
            )
            .bind(poll.question)
            .bind(op_uid)
            .bind(poll.max_votes)
            .bind(poll.change_vote)
            .fetch_one(pool)
            .await?;

            for (c_idx, label) in poll.choices.iter().enumerate() {
                sqlx::query(
                    "INSERT INTO poll_choices (poll_id, label, sort_order)
                     VALUES ($1, $2, $3)",
                )
                .bind(pid)
                .bind(*label)
                .bind(i32::try_from(c_idx).unwrap_or(0))
                .execute(pool)
                .await?;
            }
            Some(pid)
        } else {
            None
        };

        let topic_id: i64 = sqlx::query_scalar(
            "INSERT INTO topics (
                board_id, author_id, author_name_snapshot, title, slug,
                prefix_id, is_sticky, poll_id, last_post_at, created_at, updated_at
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $9, $9)
             RETURNING id",
        )
        .bind(board_id)
        .bind(op_uid)
        .bind(&op_name)
        .bind(spec.title)
        .bind(spec.slug)
        .bind(prefix_id)
        .bind(spec.is_sticky)
        .bind(poll_id)
        .bind(base_time)
        .fetch_one(pool)
        .await?;
        topics_created += 1;

        for tag_slug in spec.tags {
            let tag_name = tag_slug.replace('-', " ");
            let tag_id: i64 = sqlx::query_scalar(
                "INSERT INTO topic_tags (slug, name)
                 VALUES ($1, $2)
                 ON CONFLICT (slug) DO UPDATE SET name = EXCLUDED.name
                 RETURNING id",
            )
            .bind(*tag_slug)
            .bind(&tag_name)
            .fetch_one(pool)
            .await?;
            sqlx::query(
                "INSERT INTO topic_tag_links (topic_id, tag_id)
                 VALUES ($1, $2) ON CONFLICT DO NOTHING",
            )
            .bind(topic_id)
            .bind(tag_id)
            .execute(pool)
            .await?;
        }

        for (p_idx, pspec) in spec.posts.iter().enumerate() {
            let (aid, aname) = author_map
                .get(pspec.author)
                .cloned()
                .unwrap_or((op_uid, op_name.clone()));
            let rendered = if pspec.is_bbcode {
                render_bbcode(pspec.body, &ctx, &[])
            } else {
                render_markdown(pspec.body, &ctx)
            };
            let fmt = if pspec.is_bbcode {
                "smf_bbcode"
            } else {
                "markdown"
            };
            let subj = if p_idx == 0 {
                spec.title.to_string()
            } else {
                format!("Re: {}", spec.title)
            };
            let ptime = base_time + Duration::minutes(i64::try_from(p_idx * 42).unwrap_or(0));

            let post_id: i64 = sqlx::query_scalar(
                "INSERT INTO posts (
                    topic_id, board_id, author_id, author_name_snapshot,
                    subject, body_raw, body_format, body_html_cache, render_version,
                    created_at, search_tsv
                 )
                 VALUES (
                    $1, $2, $3, $4, $5, $6, $7, $8, 1, $9,
                    setweight(to_tsvector('english'::regconfig, COALESCE($5, '')), 'A') ||
                    setweight(to_tsvector('english'::regconfig, COALESCE($10, '')), 'B')
                 )
                 RETURNING id",
            )
            .bind(topic_id)
            .bind(board_id)
            .bind(aid)
            .bind(&aname)
            .bind(&subj)
            .bind(pspec.body)
            .bind(fmt)
            .bind(&rendered.html)
            .bind(ptime)
            .bind(&rendered.plain_text)
            .fetch_one(pool)
            .await?;
            posts_created += 1;

            if let Some((tm_label, tm_cat)) = pspec.threadmark {
                sqlx::query(
                    "INSERT INTO topic_threadmarks (topic_id, post_id, label, category, created_by)
                     VALUES ($1, $2, $3, $4, $5)
                     ON CONFLICT (post_id) DO NOTHING",
                )
                .bind(topic_id)
                .bind(post_id)
                .bind(tm_label)
                .bind(tm_cat)
                .bind(aid)
                .execute(pool)
                .await?;
            }

            if pspec.is_solution {
                sqlx::query("UPDATE topics SET solution_post_id = $2 WHERE id = $1")
                    .bind(topic_id)
                    .bind(post_id)
                    .execute(pool)
                    .await?;
            }
        }
    }

    ForumRepo::recalculate_all_counters(pool).await?;
    sqlx::query("ANALYZE categories, boards, topics, posts, users")
        .execute(pool)
        .await?;

    Ok(SeedSummary {
        categories_created: 4,
        boards_created: board_by_slug.len(),
        users_created: author_map.len(),
        topics_created,
        posts_created,
        staff_board_id: BoardId(b_staff.id),
    })
}
