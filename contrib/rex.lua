-- erence: paste this section into ~/.config/rex/init.lua, then rex config reload.
-- Keep one review per worktree in a Rex window. A label survives config reloads.
local erence_bin = os.getenv("HOME") .. "/.local/bin/erence"
local review_prefix = "erence · "
local review_bounds = { 0.05, 0.05, 0.90, 0.90 }
local review_origins = {}

local function review_root(id)
  local function terminal(method)
    return rex.block.call("com.superlogical.terminal", method, { block_id = id }) or {}
  end
  local proc = terminal("process")
  local cwd = (proc.foreground or {}).cwd
  if not cwd then
    local url = terminal("pwd").pwd or ""
    cwd = url:match("^file://[^/]*(/.*)")
    if cwd then
      cwd = cwd:gsub("%%(%x%x)", function(pair) return string.char(tonumber(pair, 16)) end)
    end
  end
  cwd = cwd or (proc.child or {}).cwd
  if not cwd then error("Rex couldn't determine this pane's directory", 0) end
  local git = rex.exec({ "git", "-C", cwd, "rev-parse", "--show-toplevel" }, { timeout = 3 })
  if git and git.ok then return git.stdout:gsub("\n$", "") end
  local jj = rex.exec({ "jj", "--repository", cwd, "root" }, { timeout = 3 })
  if jj and jj.ok then return jj.stdout:gsub("\n$", "") end
  error("Open a Git or Jujutsu repository to review it", 0)
end

-- A resumed program can return to a shell on quit. Never send focus
-- reports to that shell or to an editor running inside the viewer.
local function viewer_running(id)
  local info = rex.block.call("com.superlogical.terminal", "process", { block_id = id })
  return info and info.foreground and info.foreground.name == "erence"
end

local function erence_review(ctx, dock)
  local view = assert(rex.session.view{})
  local window
  for _, w in ipairs(view.windows) do
    if w.window_id == view.active_window_id then window = w end
  end
  if not window then error("No active Rex window", 0) end
  local current = ctx.block_id or window.focused_block_id
  local blocks, tiled = {}, {}
  for _, layer in ipairs(window.layers) do
    for _, block in ipairs(layer.blocks) do
      local entry = { id = block.block_id, label = block.label or "", layer = layer }
      blocks[entry.id] = entry
      if layer.kind == "tiled" then table.insert(tiled, entry.id) end
    end
  end
  local source = blocks[current]
  if not source then error("No focused terminal", 0) end
  local review
  if source.label:sub(1, #review_prefix) == review_prefix and viewer_running(current) then
    review = source
  else
    local root = review_root(current)
    local label = review_prefix .. root
    for _, block in pairs(blocks) do
      if block.label == label and viewer_running(block.id) then review = block end
    end
    if not review then
      local layout = { block = {
        flavor = "com.superlogical.terminal.shell", label = label,
        options = {
          cwd = root,
          command = { erence_bin, "diff", "--watch", "--rex-overlay" },
        },
      }}
      local created
      if dock then
        created = assert(rex.session.new_split{
          anchor_id = current, direction = "horizontal", side = "after",
          layout = layout, ratio = 0.50, focus = true,
        })
      else
        created = assert(rex.session.new_layer{
          window_id = window.window_id, bounds = review_bounds, layout = layout, focus = true,
        })
      end
      review_origins[created.block_ids[1]] = current
      return
    end
    review_origins[review.id] = current
  end

  local anchor = review_origins[review.id]
  if not blocks[anchor] or anchor == review.id then
    anchor = nil
    for _, id in ipairs(tiled) do
      if id ~= review.id then anchor = id; break end
    end
  end
  local floating = review.layer.kind == "floating"
  local function focus()
    assert(rex.session.focus_block{ block_id = review.id })
  end
  -- Send focus reports to the viewer only. No shell command is typed.
  local function report(code)
    assert(rex.block.call("com.superlogical.terminal", "write",
      { block_id = review.id, data = "\27[" .. code }))
  end
  if dock and floating then
    if not anchor then error("Open another pane to dock beside", 0) end
    assert(rex.session.move_block{
      block_id = review.id, anchor_block_id = anchor, side = "after",
      direction = "horizontal", ratio = 0.50,
    })
    focus()
    report("I")
  elseif dock and current == review.id then
    assert(rex.session.float_block{ block_id = review.id, bounds = review_bounds })
    focus()
  elseif dock or (not floating and current ~= review.id) then
    focus()
  elseif current == review.id then
    if not floating then
      if not anchor then error("Open another pane before hiding the review", 0) end
      local moved = assert(rex.session.float_block{ block_id = review.id, bounds = review_bounds })
      review.layer.layer_id = moved.layer_id
    end
    report("O")
    assert(rex.session.set_layer_state{ layer_id = review.layer.layer_id, state = "minimized" })
    if anchor then assert(rex.session.focus_block{ block_id = anchor }) end
  else
    assert(rex.session.set_layer_state{
      layer_id = review.layer.layer_id, state = "normal", focus = true,
    })
    report("I")
  end
end

rex.action{ name = "erence_review", title = "Toggle erence review",
  run = function(ctx) erence_review(ctx, false) end }
rex.action{ name = "erence_dock", title = "Dock or float erence",
  run = function(ctx) erence_review(ctx, true) end }
rex.bind("ctrl+b>d", "erence_review")
rex.bind("ctrl+b>shift+d", "erence_dock")

-- Only allow erence to restore an opaque review ID, with no extra arguments.
rex.set("resume.trust.erence", { command = { erence_bin, "resume", rex.match.id } })
