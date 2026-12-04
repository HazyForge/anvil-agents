use crate::iso_part_catalog;

// Complete 82-part catalog mapped 1:1 from `assets/excalidraw/anvil-agents-parts.excalidrawlib`.
iso_part_catalog! {
    // grid
    GridLegend      => ("anvil-part-00", "1 cell = 10", "grid"),
    Grid16x12       => ("anvil-part-01", "grid 16 x 12", "grid"),

    // floors in cells
    Floor4x4        => ("anvil-part-02", "4 x 4", "floors"),
    Floor8x4        => ("anvil-part-03", "8 x 4", "floors"),
    Floor8x8        => ("anvil-part-04", "8 x 8", "floors"),
    Floor12x8       => ("anvil-part-05", "12 x 8", "floors"),
    Floor16x8       => ("anvil-part-06", "16 x 8", "floors"),
    Floor16x12      => ("anvil-part-07", "16 x 12", "floors"),

    // belts width x length
    Belt2x4         => ("anvil-part-08", "2 x 4", "belts"),
    Belt2x8         => ("anvil-part-09", "2 x 8", "belts"),
    Belt2x12        => ("anvil-part-10", "2 x 12", "belts"),
    Belt2x16        => ("anvil-part-11", "2 x 16", "belts"),
    Belt3x4         => ("anvil-part-12", "3 x 4", "belts"),
    Belt3x8         => ("anvil-part-13", "3 x 8", "belts"),
    Belt3x12        => ("anvil-part-14", "3 x 12", "belts"),
    Belt3x16        => ("anvil-part-15", "3 x 16", "belts"),

    // ground
    FloorGrey       => ("anvil-part-16", "floor (grey)", "ground"),
    FloorOrange     => ("anvil-part-17", "floor (orange)", "ground"),
    FloorPurple     => ("anvil-part-18", "floor (purple)", "ground"),
    FloorGreen      => ("anvil-part-19", "floor (green)", "ground"),
    FloorBlue       => ("anvil-part-20", "floor (blue)", "ground"),
    BeltDark        => ("anvil-part-21", "belt (dark)", "ground"),
    BeltOrange      => ("anvil-part-22", "belt (orange)", "ground"),
    LaneBelt        => ("anvil-part-23", "lane belt", "ground"),
    Turntable       => ("anvil-part-24", "turntable", "ground"),
    Floors1To5      => ("anvil-part-25", "floors 1-5", "ground"),

    // moving
    Message         => ("anvil-part-26", "message", "moving"),
    Struck          => ("anvil-part-27", "struck", "moving"),
    Tray            => ("anvil-part-28", "tray", "moving"),
    TrayProject     => ("anvil-part-29", "tray + project", "moving"),
    Request         => ("anvil-part-30", "request", "moving"),
    Bundle          => ("anvil-part-31", "bundle", "moving"),
    Crate           => ("anvil-part-32", "crate", "moving"),
    Bin             => ("anvil-part-33", "bin", "moving"),

    // machines
    Machine         => ("anvil-part-34", "machine", "machines"),
    MachineLlm      => ("anvil-part-35", "machine + LLM", "machines"),
    LlmGem          => ("anvil-part-36", "LLM", "machines"),
    Cutter          => ("anvil-part-37", "cutter", "machines"),
    Categorizer     => ("anvil-part-38", "categorizer", "machines"),
    Adapter         => ("anvil-part-39", "adapter", "machines"),
    SwapCombos      => ("anvil-part-40", "swap combos", "machines"),
    Agent           => ("anvil-part-41", "agent", "machines"),
    EmptySocket     => ("anvil-part-42", "empty socket", "machines"),
    Timer           => ("anvil-part-43", "timer", "machines"),
    Phone           => ("anvil-part-44", "phone", "machines"),
    Lens            => ("anvil-part-45", "lens", "machines"),
    Crane           => ("anvil-part-46", "crane", "machines"),
    CraneAi         => ("anvil-part-47", "crane + AI", "machines"),
    AiModule        => ("anvil-part-48", "AI module", "machines"),

    // memory
    Stack           => ("anvil-part-49", "stack", "memory"),
    ProjectStack    => ("anvil-part-50", "project stack", "memory"),
    Summary         => ("anvil-part-51", "summary", "memory"),
    ThreadTail      => ("anvil-part-52", "thread tail", "memory"),
    Plinth          => ("anvil-part-53", "plinth", "memory"),
    GitLog          => ("anvil-part-54", "Git log", "memory"),
    SessionHistory  => ("anvil-part-55", "session history", "memory"),
    NewProject      => ("anvil-part-56", "new project", "memory"),
    Correction      => ("anvil-part-57", "correction", "memory"),
    OutputBus       => ("anvil-part-58", "output bus", "memory"),
    DropSlot        => ("anvil-part-59", "drop slot", "memory"),
    Yeet            => ("anvil-part-60", "yeet", "memory"),

    // lane kit
    Skill           => ("anvil-part-61", "skill", "lane_kit"),
    Tool            => ("anvil-part-62", "tool", "lane_kit"),
    Context         => ("anvil-part-63", "context", "lane_kit"),
    Kb              => ("anvil-part-64", "KB", "lane_kit"),
    LaneKit         => ("anvil-part-65", "lane kit", "lane_kit"),

    // colours / badges
    ProjectA        => ("anvil-part-66", "project A", "colours"),
    ProjectB        => ("anvil-part-67", "project B", "colours"),
    ProjectC        => ("anvil-part-68", "project C", "colours"),
    BadgeNew        => ("anvil-part-69", "new", "colours"),
    BadgeNoProject  => ("anvil-part-70", "no project", "colours"),
    BadgeUnsure     => ("anvil-part-71", "unsure", "colours"),
    BadgeCode       => ("anvil-part-72", "code", "colours"),
    BadgeLlm        => ("anvil-part-73", "LLM badge", "colours"),
    InProgress      => ("anvil-part-74", "in progress", "colours"),

    // arrows & overlays
    ArrowFlow       => ("anvil-part-75", "flow", "arrows"),
    ArrowReads      => ("anvil-part-76", "reads", "arrows"),
    ArrowSteer      => ("anvil-part-77", "steer", "arrows"),
    ArrowQueue      => ("anvil-part-78", "queue", "arrows"),
    ArrowSameThing  => ("anvil-part-79", "same thing", "arrows"),
    StepBadge       => ("anvil-part-80", "step", "arrows"),
    AskUser         => ("anvil-part-81", "ask user", "arrows"),
}

impl IsoPart {
    /// Choose the canonical color badge (`A`, `B`, `C`, `D`) for project slot `index`.
    pub const fn project_badge(index: usize) -> Self {
        match index % 4 {
            0 => Self::ProjectA,
            1 => Self::ProjectB,
            2 => Self::ProjectC,
            _ => Self::BadgeNew,
        }
    }
}
