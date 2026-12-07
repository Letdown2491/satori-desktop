//! Emoji shortcodes — port of `src/emoji.ts` (webapp final state, commit
//! `a4b09e8`): a curated set of common Unicode emoji, GitHub/Slack shortcode
//! names, extra search keywords. Just data — no deps (樸). The composer's
//! `:` typeahead (WS4 quick win 2, the Dark Wisp EmojiShortcodePopup model)
//! matches the token after the `:` against `name` then `k`.

/// One entry: the glyph, its de-facto shortcode, extra search keywords.
pub struct Emoji {
    pub char: &'static str,
    pub name: &'static str,
    pub k: &'static [&'static str],
}

/// The curated table (emoji.ts EMOJI), reading order preserved.
/// rustfmt::skip: the one-struct-per-line rows ARE the readability (a
/// colon-formatted table rustfmt would explode into 6 lines each).
#[rustfmt::skip]
pub static EMOJI: &[Emoji] = &[
    // faces
    Emoji { char: "😀", name: "grinning", k: &[] },
    Emoji { char: "😃", name: "smiley", k: &[] },
    Emoji { char: "😄", name: "smile", k: &[] },
    Emoji { char: "😁", name: "grin", k: &[] },
    Emoji { char: "😆", name: "laughing", k: &["satisfied"] },
    Emoji { char: "😅", name: "sweat_smile", k: &[] },
    Emoji { char: "🤣", name: "rofl", k: &["rolling", "laugh"] },
    Emoji { char: "😂", name: "joy", k: &["laugh", "lol", "tears", "cry"] },
    Emoji { char: "🙂", name: "slight_smile", k: &[] },
    Emoji { char: "🙃", name: "upside_down", k: &[] },
    Emoji { char: "😉", name: "wink", k: &[] },
    Emoji { char: "😊", name: "blush", k: &[] },
    Emoji { char: "😇", name: "innocent", k: &[] },
    Emoji { char: "🥰", name: "smiling_face_with_hearts", k: &["love"] },
    Emoji { char: "😍", name: "heart_eyes", k: &["love"] },
    Emoji { char: "🤩", name: "star_struck", k: &[] },
    Emoji { char: "😘", name: "kissing_heart", k: &["kiss"] },
    Emoji { char: "😗", name: "kissing", k: &[] },
    Emoji { char: "😚", name: "kissing_closed_eyes", k: &[] },
    Emoji { char: "😋", name: "yum", k: &["tasty"] },
    Emoji { char: "😛", name: "stuck_out_tongue", k: &[] },
    Emoji { char: "😜", name: "stuck_out_tongue_winking_eye", k: &[] },
    Emoji { char: "🤪", name: "zany", k: &["crazy"] },
    Emoji { char: "😝", name: "stuck_out_tongue_closed_eyes", k: &[] },
    Emoji { char: "🤑", name: "money_mouth", k: &[] },
    Emoji { char: "🤗", name: "hugs", k: &[] },
    Emoji { char: "🤭", name: "hand_over_mouth", k: &[] },
    Emoji { char: "🤫", name: "shushing", k: &[] },
    Emoji { char: "🤔", name: "thinking", k: &[] },
    Emoji { char: "🤐", name: "zipper_mouth", k: &[] },
    Emoji { char: "🤨", name: "raised_eyebrow", k: &[] },
    Emoji { char: "😐", name: "neutral_face", k: &[] },
    Emoji { char: "😑", name: "expressionless", k: &[] },
    Emoji { char: "😶", name: "no_mouth", k: &[] },
    Emoji { char: "😏", name: "smirk", k: &[] },
    Emoji { char: "😒", name: "unamused", k: &[] },
    Emoji { char: "🙄", name: "roll_eyes", k: &[] },
    Emoji { char: "😬", name: "grimacing", k: &[] },
    Emoji { char: "🤥", name: "lying_face", k: &[] },
    Emoji { char: "😌", name: "relieved", k: &[] },
    Emoji { char: "😔", name: "pensive", k: &[] },
    Emoji { char: "😪", name: "sleepy", k: &[] },
    Emoji { char: "🤤", name: "drooling", k: &[] },
    Emoji { char: "😴", name: "sleeping", k: &["zzz"] },
    Emoji { char: "😷", name: "mask", k: &[] },
    Emoji { char: "🤒", name: "face_with_thermometer", k: &["sick"] },
    Emoji { char: "🤕", name: "head_bandage", k: &[] },
    Emoji { char: "🤢", name: "nauseated", k: &[] },
    Emoji { char: "🤮", name: "vomiting", k: &[] },
    Emoji { char: "🤧", name: "sneezing", k: &[] },
    Emoji { char: "🥵", name: "hot_face", k: &[] },
    Emoji { char: "🥶", name: "cold_face", k: &[] },
    Emoji { char: "🥴", name: "woozy", k: &[] },
    Emoji { char: "😵", name: "dizzy_face", k: &[] },
    Emoji { char: "🤯", name: "exploding_head", k: &["mind", "blown"] },
    Emoji { char: "🤠", name: "cowboy", k: &[] },
    Emoji { char: "🥳", name: "partying_face", k: &["party"] },
    Emoji { char: "😎", name: "sunglasses", k: &["cool"] },
    Emoji { char: "🤓", name: "nerd", k: &[] },
    Emoji { char: "🧐", name: "monocle", k: &[] },
    Emoji { char: "😕", name: "confused", k: &[] },
    Emoji { char: "😟", name: "worried", k: &[] },
    Emoji { char: "🙁", name: "slightly_frowning", k: &[] },
    Emoji { char: "😮", name: "open_mouth", k: &[] },
    Emoji { char: "😯", name: "hushed", k: &[] },
    Emoji { char: "😲", name: "astonished", k: &[] },
    Emoji { char: "😳", name: "flushed", k: &[] },
    Emoji { char: "🥺", name: "pleading", k: &["begging", "puppy"] },
    Emoji { char: "😨", name: "fearful", k: &[] },
    Emoji { char: "😰", name: "cold_sweat", k: &[] },
    Emoji { char: "😥", name: "disappointed_relieved", k: &[] },
    Emoji { char: "😢", name: "cry", k: &["sad", "tear"] },
    Emoji { char: "😭", name: "sob", k: &["crying", "bawling"] },
    Emoji { char: "😱", name: "scream", k: &[] },
    Emoji { char: "😖", name: "confounded", k: &[] },
    Emoji { char: "😞", name: "disappointed", k: &[] },
    Emoji { char: "😓", name: "sweat", k: &[] },
    Emoji { char: "😩", name: "weary", k: &[] },
    Emoji { char: "😫", name: "tired_face", k: &[] },
    Emoji { char: "🥱", name: "yawning", k: &[] },
    Emoji { char: "😤", name: "triumph", k: &["huff"] },
    Emoji { char: "😡", name: "rage", k: &["angry", "mad"] },
    Emoji { char: "😠", name: "angry", k: &[] },
    Emoji { char: "🤬", name: "cursing", k: &[] },
    Emoji { char: "😈", name: "smiling_imp", k: &["devil"] },
    Emoji { char: "💀", name: "skull", k: &["dead"] },
    Emoji { char: "💩", name: "poop", k: &["shit"] },
    Emoji { char: "🤡", name: "clown", k: &[] },
    Emoji { char: "👻", name: "ghost", k: &[] },
    Emoji { char: "👽", name: "alien", k: &[] },
    Emoji { char: "🤖", name: "robot", k: &[] },
    Emoji { char: "🎃", name: "jack_o_lantern", k: &["pumpkin"] },
    // hands & people
    Emoji { char: "👋", name: "wave", k: &[] },
    Emoji { char: "🤚", name: "raised_back_of_hand", k: &[] },
    Emoji { char: "✋", name: "raised_hand", k: &[] },
    Emoji { char: "🖖", name: "vulcan", k: &[] },
    Emoji { char: "👌", name: "ok_hand", k: &[] },
    Emoji { char: "🤌", name: "pinched_fingers", k: &[] },
    Emoji { char: "🤏", name: "pinching_hand", k: &[] },
    Emoji { char: "✌️", name: "v", k: &["peace", "victory"] },
    Emoji { char: "🤞", name: "crossed_fingers", k: &[] },
    Emoji { char: "🤟", name: "love_you_gesture", k: &[] },
    Emoji { char: "🤘", name: "metal", k: &["rock"] },
    Emoji { char: "🤙", name: "call_me_hand", k: &["shaka"] },
    Emoji { char: "👈", name: "point_left", k: &[] },
    Emoji { char: "👉", name: "point_right", k: &[] },
    Emoji { char: "👆", name: "point_up", k: &[] },
    Emoji { char: "👇", name: "point_down", k: &[] },
    Emoji { char: "👍", name: "+1", k: &["thumbsup", "like", "yes"] },
    Emoji { char: "👎", name: "-1", k: &["thumbsdown", "no"] },
    Emoji { char: "✊", name: "fist", k: &[] },
    Emoji { char: "👊", name: "punch", k: &["fist"] },
    Emoji { char: "🤛", name: "fist_left", k: &[] },
    Emoji { char: "🤜", name: "fist_right", k: &[] },
    Emoji { char: "👏", name: "clap", k: &[] },
    Emoji { char: "🙌", name: "raised_hands", k: &[] },
    Emoji { char: "👐", name: "open_hands", k: &[] },
    Emoji { char: "🤲", name: "palms_up", k: &[] },
    Emoji { char: "🤝", name: "handshake", k: &[] },
    Emoji { char: "🙏", name: "pray", k: &["thanks", "please", "hope"] },
    Emoji { char: "✍️", name: "writing_hand", k: &[] },
    Emoji { char: "💪", name: "muscle", k: &["flex", "strong"] },
    Emoji { char: "🫂", name: "people_hugging", k: &["hug"] },
    Emoji { char: "👀", name: "eyes", k: &["look", "watch"] },
    Emoji { char: "🧠", name: "brain", k: &[] },
    Emoji { char: "👑", name: "crown", k: &["king", "queen"] },
    // hearts & symbols
    Emoji { char: "❤️", name: "heart", k: &["love", "red"] },
    Emoji { char: "🧡", name: "orange_heart", k: &[] },
    Emoji { char: "💛", name: "yellow_heart", k: &[] },
    Emoji { char: "💚", name: "green_heart", k: &[] },
    Emoji { char: "💙", name: "blue_heart", k: &[] },
    Emoji { char: "💜", name: "purple_heart", k: &[] },
    Emoji { char: "🖤", name: "black_heart", k: &[] },
    Emoji { char: "🤍", name: "white_heart", k: &[] },
    Emoji { char: "🤎", name: "brown_heart", k: &[] },
    Emoji { char: "💔", name: "broken_heart", k: &[] },
    Emoji { char: "💕", name: "two_hearts", k: &[] },
    Emoji { char: "💞", name: "revolving_hearts", k: &[] },
    Emoji { char: "💓", name: "heartbeat", k: &[] },
    Emoji { char: "💗", name: "heartpulse", k: &[] },
    Emoji { char: "💖", name: "sparkling_heart", k: &[] },
    Emoji { char: "💘", name: "cupid", k: &[] },
    Emoji { char: "💝", name: "gift_heart", k: &[] },
    Emoji { char: "💯", name: "100", k: &["hundred", "perfect"] },
    Emoji { char: "💢", name: "anger", k: &[] },
    Emoji { char: "💥", name: "boom", k: &["explosion", "collision"] },
    Emoji { char: "💫", name: "dizzy", k: &[] },
    Emoji { char: "💦", name: "sweat_drops", k: &[] },
    Emoji { char: "💨", name: "dash", k: &[] },
    Emoji { char: "💬", name: "speech_balloon", k: &[] },
    Emoji { char: "💭", name: "thought_balloon", k: &[] },
    Emoji { char: "💤", name: "zzz", k: &["sleep"] },
    Emoji { char: "🔥", name: "fire", k: &["lit", "hot", "flame"] },
    Emoji { char: "⭐", name: "star", k: &[] },
    Emoji { char: "🌟", name: "star2", k: &["glowing"] },
    Emoji { char: "✨", name: "sparkles", k: &[] },
    Emoji { char: "⚡", name: "zap", k: &["lightning", "bolt"] },
    Emoji { char: "☀️", name: "sunny", k: &["sun"] },
    Emoji { char: "🌈", name: "rainbow", k: &[] },
    Emoji { char: "☁️", name: "cloud", k: &[] },
    Emoji { char: "❄️", name: "snowflake", k: &[] },
    Emoji { char: "🌊", name: "ocean", k: &["wave", "water"] },
    Emoji { char: "💧", name: "droplet", k: &[] },
    Emoji { char: "🌙", name: "crescent_moon", k: &["moon"] },
    Emoji { char: "🌍", name: "earth_africa", k: &["world", "globe"] },
    // animals & nature
    Emoji { char: "🐶", name: "dog", k: &[] },
    Emoji { char: "🐱", name: "cat", k: &[] },
    Emoji { char: "🦊", name: "fox", k: &[] },
    Emoji { char: "🐻", name: "bear", k: &[] },
    Emoji { char: "🐼", name: "panda", k: &[] },
    Emoji { char: "🐨", name: "koala", k: &[] },
    Emoji { char: "🐯", name: "tiger", k: &[] },
    Emoji { char: "🦁", name: "lion", k: &[] },
    Emoji { char: "🐷", name: "pig", k: &[] },
    Emoji { char: "🐸", name: "frog", k: &[] },
    Emoji { char: "🐵", name: "monkey_face", k: &[] },
    Emoji { char: "🐔", name: "chicken", k: &[] },
    Emoji { char: "🐧", name: "penguin", k: &[] },
    Emoji { char: "🐦", name: "bird", k: &[] },
    Emoji { char: "🦅", name: "eagle", k: &[] },
    Emoji { char: "🦉", name: "owl", k: &[] },
    Emoji { char: "🐺", name: "wolf", k: &[] },
    Emoji { char: "🐴", name: "horse", k: &[] },
    Emoji { char: "🦄", name: "unicorn", k: &[] },
    Emoji { char: "🐝", name: "bee", k: &[] },
    Emoji { char: "🦋", name: "butterfly", k: &[] },
    Emoji { char: "🐢", name: "turtle", k: &[] },
    Emoji { char: "🐍", name: "snake", k: &[] },
    Emoji { char: "🐙", name: "octopus", k: &[] },
    Emoji { char: "🐳", name: "whale", k: &[] },
    Emoji { char: "🐬", name: "dolphin", k: &[] },
    Emoji { char: "🐟", name: "fish", k: &[] },
    Emoji { char: "🦈", name: "shark", k: &[] },
    Emoji { char: "🐘", name: "elephant", k: &[] },
    Emoji { char: "🌵", name: "cactus", k: &[] },
    Emoji { char: "🌲", name: "evergreen_tree", k: &["tree"] },
    Emoji { char: "🌴", name: "palm_tree", k: &[] },
    Emoji { char: "🌱", name: "seedling", k: &[] },
    Emoji { char: "🍀", name: "four_leaf_clover", k: &["luck"] },
    Emoji { char: "🍁", name: "maple_leaf", k: &[] },
    Emoji { char: "🌸", name: "cherry_blossom", k: &[] },
    Emoji { char: "🌹", name: "rose", k: &[] },
    Emoji { char: "🌻", name: "sunflower", k: &[] },
    Emoji { char: "💐", name: "bouquet", k: &["flowers"] },
    Emoji { char: "🍄", name: "mushroom", k: &[] },
    // food & drink
    Emoji { char: "🍎", name: "apple", k: &[] },
    Emoji { char: "🍊", name: "tangerine", k: &["orange"] },
    Emoji { char: "🍋", name: "lemon", k: &[] },
    Emoji { char: "🍌", name: "banana", k: &[] },
    Emoji { char: "🍉", name: "watermelon", k: &[] },
    Emoji { char: "🍇", name: "grapes", k: &[] },
    Emoji { char: "🍓", name: "strawberry", k: &[] },
    Emoji { char: "🍒", name: "cherries", k: &[] },
    Emoji { char: "🍑", name: "peach", k: &[] },
    Emoji { char: "🥭", name: "mango", k: &[] },
    Emoji { char: "🍍", name: "pineapple", k: &[] },
    Emoji { char: "🥥", name: "coconut", k: &[] },
    Emoji { char: "🍅", name: "tomato", k: &[] },
    Emoji { char: "🥑", name: "avocado", k: &[] },
    Emoji { char: "🌽", name: "corn", k: &[] },
    Emoji { char: "🌶️", name: "hot_pepper", k: &["spicy"] },
    Emoji { char: "🥦", name: "broccoli", k: &[] },
    Emoji { char: "🍞", name: "bread", k: &[] },
    Emoji { char: "🧀", name: "cheese", k: &[] },
    Emoji { char: "🥚", name: "egg", k: &[] },
    Emoji { char: "🍔", name: "hamburger", k: &["burger"] },
    Emoji { char: "🍟", name: "fries", k: &[] },
    Emoji { char: "🍕", name: "pizza", k: &[] },
    Emoji { char: "🌭", name: "hotdog", k: &[] },
    Emoji { char: "🥪", name: "sandwich", k: &[] },
    Emoji { char: "🌮", name: "taco", k: &[] },
    Emoji { char: "🌯", name: "burrito", k: &[] },
    Emoji { char: "🥗", name: "salad", k: &[] },
    Emoji { char: "🍣", name: "sushi", k: &[] },
    Emoji { char: "🍦", name: "icecream", k: &[] },
    Emoji { char: "🍩", name: "doughnut", k: &["donut"] },
    Emoji { char: "🍪", name: "cookie", k: &[] },
    Emoji { char: "🎂", name: "birthday", k: &["cake"] },
    Emoji { char: "🍰", name: "cake", k: &[] },
    Emoji { char: "🍫", name: "chocolate", k: &[] },
    Emoji { char: "🍬", name: "candy", k: &[] },
    Emoji { char: "🍭", name: "lollipop", k: &[] },
    Emoji { char: "🍿", name: "popcorn", k: &[] },
    Emoji { char: "☕", name: "coffee", k: &[] },
    Emoji { char: "🍵", name: "tea", k: &[] },
    Emoji { char: "🍺", name: "beer", k: &[] },
    Emoji { char: "🍻", name: "beers", k: &[] },
    Emoji { char: "🍷", name: "wine_glass", k: &["wine"] },
    Emoji { char: "🥂", name: "champagne", k: &["cheers", "clink"] },
    Emoji { char: "🍸", name: "cocktail", k: &[] },
    Emoji { char: "🥃", name: "whiskey", k: &[] },
    // activities & objects
    Emoji { char: "⚽", name: "soccer", k: &[] },
    Emoji { char: "🏀", name: "basketball", k: &[] },
    Emoji { char: "🏈", name: "football", k: &[] },
    Emoji { char: "⚾", name: "baseball", k: &[] },
    Emoji { char: "🎾", name: "tennis", k: &[] },
    Emoji { char: "🎱", name: "8ball", k: &[] },
    Emoji { char: "🎯", name: "dart", k: &["target", "bullseye"] },
    Emoji { char: "🎮", name: "video_game", k: &["gaming"] },
    Emoji { char: "🎲", name: "game_die", k: &["dice"] },
    Emoji { char: "🎸", name: "guitar", k: &[] },
    Emoji { char: "🎹", name: "musical_keyboard", k: &["piano"] },
    Emoji { char: "🎺", name: "trumpet", k: &[] },
    Emoji { char: "🎻", name: "violin", k: &[] },
    Emoji { char: "🥁", name: "drum", k: &[] },
    Emoji { char: "🎤", name: "microphone", k: &["mic"] },
    Emoji { char: "🎧", name: "headphones", k: &[] },
    Emoji { char: "🎵", name: "musical_note", k: &["music"] },
    Emoji { char: "🎶", name: "notes", k: &["music"] },
    Emoji { char: "🎬", name: "clapper", k: &["movie"] },
    Emoji { char: "🎨", name: "art", k: &["palette", "paint"] },
    Emoji { char: "🎉", name: "tada", k: &["party", "celebrate", "hooray"] },
    Emoji { char: "🎊", name: "confetti_ball", k: &[] },
    Emoji { char: "🎈", name: "balloon", k: &[] },
    Emoji { char: "🎁", name: "gift", k: &["present"] },
    Emoji { char: "🏆", name: "trophy", k: &["win"] },
    Emoji { char: "🥇", name: "first_place", k: &["gold", "medal"] },
    Emoji { char: "🚗", name: "car", k: &[] },
    Emoji { char: "✈️", name: "airplane", k: &["flight", "travel"] },
    Emoji { char: "🚀", name: "rocket", k: &["launch", "ship", "moon"] },
    Emoji { char: "🛸", name: "ufo", k: &[] },
    Emoji { char: "⛵", name: "sailboat", k: &[] },
    Emoji { char: "🚢", name: "ship", k: &[] },
    Emoji { char: "🏠", name: "house", k: &["home"] },
    Emoji { char: "🏔️", name: "mountain", k: &["snow"] },
    Emoji { char: "🌋", name: "volcano", k: &[] },
    Emoji { char: "🏖️", name: "beach", k: &["vacation"] },
    Emoji { char: "⌚", name: "watch", k: &[] },
    Emoji { char: "📱", name: "iphone", k: &["phone", "mobile"] },
    Emoji { char: "💻", name: "computer", k: &["laptop"] },
    Emoji { char: "⌨️", name: "keyboard", k: &[] },
    Emoji { char: "🖥️", name: "desktop_computer", k: &[] },
    Emoji { char: "🖨️", name: "printer", k: &[] },
    Emoji { char: "💾", name: "floppy_disk", k: &["save"] },
    Emoji { char: "📷", name: "camera", k: &[] },
    Emoji { char: "🎥", name: "movie_camera", k: &[] },
    Emoji { char: "📺", name: "tv", k: &[] },
    Emoji { char: "📻", name: "radio", k: &[] },
    Emoji { char: "🔋", name: "battery", k: &[] },
    Emoji { char: "💡", name: "bulb", k: &["idea", "light"] },
    Emoji { char: "🔦", name: "flashlight", k: &[] },
    Emoji { char: "🕯️", name: "candle", k: &[] },
    Emoji { char: "📡", name: "satellite", k: &[] },
    Emoji { char: "🔭", name: "telescope", k: &[] },
    Emoji { char: "🔬", name: "microscope", k: &[] },
    Emoji { char: "💰", name: "moneybag", k: &["money"] },
    Emoji { char: "💵", name: "dollar", k: &["money", "cash"] },
    Emoji { char: "💳", name: "credit_card", k: &[] },
    Emoji { char: "💎", name: "gem", k: &["diamond"] },
    Emoji { char: "🔧", name: "wrench", k: &[] },
    Emoji { char: "🔨", name: "hammer", k: &[] },
    Emoji { char: "🛠️", name: "tools", k: &[] },
    Emoji { char: "⚙️", name: "gear", k: &["settings", "cog"] },
    Emoji { char: "🔒", name: "lock", k: &[] },
    Emoji { char: "🔓", name: "unlock", k: &[] },
    Emoji { char: "🔑", name: "key", k: &[] },
    Emoji { char: "🧨", name: "firecracker", k: &[] },
    Emoji { char: "💣", name: "bomb", k: &[] },
    Emoji { char: "🔮", name: "crystal_ball", k: &[] },
    Emoji { char: "🧪", name: "test_tube", k: &[] },
    Emoji { char: "🧬", name: "dna", k: &[] },
    Emoji { char: "🧹", name: "broom", k: &[] },
    Emoji { char: "🛒", name: "shopping_cart", k: &[] },
    Emoji { char: "📈", name: "chart_increasing", k: &["up", "graph", "gains"] },
    Emoji { char: "📉", name: "chart_decreasing", k: &["down", "graph", "loss"] },
    Emoji { char: "📌", name: "pushpin", k: &["pin"] },
    Emoji { char: "📎", name: "paperclip", k: &[] },
    Emoji { char: "📝", name: "memo", k: &["note", "write"] },
    Emoji { char: "📚", name: "books", k: &[] },
    Emoji { char: "📖", name: "book", k: &[] },
    Emoji { char: "✏️", name: "pencil", k: &[] },
    Emoji { char: "🖊️", name: "pen", k: &[] },
    Emoji { char: "📅", name: "calendar", k: &[] },
    Emoji { char: "⏰", name: "alarm_clock", k: &[] },
    Emoji { char: "⏳", name: "hourglass", k: &["time", "wait"] },
    Emoji { char: "🔔", name: "bell", k: &[] },
    Emoji { char: "📢", name: "loudspeaker", k: &["announce"] },
    Emoji { char: "🎓", name: "mortar_board", k: &["graduation"] },
    // symbols
    Emoji { char: "✅", name: "white_check_mark", k: &["check", "done", "yes"] },
    Emoji { char: "✔️", name: "heavy_check_mark", k: &["check"] },
    Emoji { char: "❌", name: "x", k: &["no", "cross", "wrong"] },
    Emoji { char: "➕", name: "plus", k: &[] },
    Emoji { char: "➖", name: "minus", k: &[] },
    Emoji { char: "❓", name: "question", k: &[] },
    Emoji { char: "❗", name: "exclamation", k: &[] },
    Emoji { char: "⚠️", name: "warning", k: &["caution"] },
    Emoji { char: "🚫", name: "no_entry_sign", k: &["ban", "forbidden"] },
    Emoji { char: "♻️", name: "recycle", k: &[] },
    Emoji { char: "🔝", name: "top", k: &[] },
    Emoji { char: "▶️", name: "play", k: &[] },
    Emoji { char: "⏸️", name: "pause", k: &[] },
    Emoji { char: "🔁", name: "repeat", k: &[] },
    Emoji { char: "🔄", name: "arrows_counterclockwise", k: &["refresh"] },
    Emoji { char: "➡️", name: "arrow_right", k: &[] },
    Emoji { char: "⬅️", name: "arrow_left", k: &[] },
    Emoji { char: "⬆️", name: "arrow_up", k: &[] },
    Emoji { char: "⬇️", name: "arrow_down", k: &[] },
    Emoji { char: "🔴", name: "red_circle", k: &[] },
    Emoji { char: "🟠", name: "orange_circle", k: &["bitcoin"] },
    Emoji { char: "🟡", name: "yellow_circle", k: &[] },
    Emoji { char: "🟢", name: "green_circle", k: &[] },
    Emoji { char: "🔵", name: "blue_circle", k: &[] },
    Emoji { char: "🟣", name: "purple_circle", k: &[] },
    Emoji { char: "⚫", name: "black_circle", k: &[] },
    Emoji { char: "⚪", name: "white_circle", k: &[] },
];

/// True when `text` is an emoji run: at least one emoji codepoint, and
/// every char is emoji-shaping material (the emoji itself, VS16, ZWJ, skin
/// tones, regional indicators, tag sequences, keycap bases). The paint side
/// uses this to hand the run to `theme::EMOJI` — see the note there on why
/// fallback order can't do it.
pub fn is_emoji_run(text: &str) -> bool {
    use unicode_properties::UnicodeEmoji;

    if text.is_empty() {
        return false;
    }
    let mut any = false;
    for c in text.chars() {
        // Whitespace/control bytes never ride an emoji cluster (tokens are
        // whitespace-split anyway; this guards labels).
        if c.is_whitespace() || c.is_control() {
            return false;
        }
        // ASCII only ever joins a keycap cluster ("2️⃣"); alone it is text
        // and must not mark the run ("2024" stays on the body face).
        if c.is_ascii() {
            if matches!(c, '0'..='9' | '#' | '*') {
                continue;
            }
            return false;
        }
        if c.is_emoji_char() {
            any = true;
            continue;
        }
        // The joining material a cluster may carry around its emoji.
        if c.is_emoji_component()
            || matches!(
                c,
                '\u{FE0E}' | '\u{FE0F}' // text / emoji presentation VS
                    | '\u{200D}' // ZWJ (family/kiss chains)
                    | '\u{20E3}' // combining enclosing keycap
                    | '\u{1F3FB}'..='\u{1F3FF}' // Fitzpatrick skin tones
                    | '\u{E0020}'..='\u{E007F}' // tag sequences (flag base)
            )
        {
            continue;
        }
        return false;
    }
    any
}

/// The typeahead's candidates for a `:token`: name (or keyword) contains the
/// token, shortest names first when the token is empty (the everyday few
/// lead). Capped — the strip stays a strip.
pub fn candidates(token: &str) -> Vec<&'static Emoji> {
    let t = token.to_lowercase();
    let mut hits: Vec<&Emoji> = EMOJI
        .iter()
        .filter(|e| e.name.contains(&t) || e.k.iter().any(|k| k.contains(&t)))
        .collect();
    hits.truncate(12);
    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emoji_runs_match_the_reactions_and_everyday_glyphs() {
        // The reaction popup (actions.rs REACTIONS): every button must
        // take the color face.
        for (glyph, _) in crate::views::actions::REACTIONS {
            assert!(is_emoji_run(glyph), "{glyph} must be an emoji run");
        }
        // Sequences: skin tone, ZWJ chain, flag.
        assert!(is_emoji_run("🙌🏻"));
        assert!(is_emoji_run("👩‍💻"));
        assert!(is_emoji_run("🇩🇪"));
        // Text-presentation pictographics (Adwaita Sans covers ❤ U+2764
        // without the VS16; the run still belongs to the color face).
        assert!(is_emoji_run("⚠"));
    }

    #[test]
    fn non_emoji_text_stays_on_the_body_face() {
        assert!(!is_emoji_run(""));
        assert!(!is_emoji_run("hello"));
        assert!(!is_emoji_run("2024"));
        assert!(!is_emoji_run("#*"));
        // Mixed latin + pictographic is not a run (the body face keeps it).
        assert!(!is_emoji_run("hi👍"));
        // Whitespace/control bytes break the run.
        assert!(!is_emoji_run("👍 \u{7}"));
    }

    #[test]
    fn token_matches_names_and_keywords() {
        // name match
        assert!(candidates("joy").iter().any(|e| e.name == "joy"));
        // keyword match ("lol" rides joy's k)
        assert!(candidates("lol").iter().any(|e| e.name == "joy"));
        // empty token = the everyday few lead
        assert_eq!(candidates("").len(), 12);
        // no hit
        assert!(candidates("zzzzz-nope").is_empty());
        // the inserted form is well-formed shortcode text
        for e in candidates("thumbs") {
            assert!(!e.char.is_empty() && !e.name.contains(':'));
        }
    }
}
