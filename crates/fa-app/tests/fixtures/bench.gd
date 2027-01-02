extends SceneTree
var mutex := Mutex.new()
var ready := Semaphore.new()
var worker := Thread.new()
func compute():
	var result := 0
	for i in 800:
		for j in 800:
			result += i + j
	return result
func pause():
	OS.delay_msec(20)
func hold():
	mutex.lock()
	ready.post()
	OS.delay_msec(20)
	mutex.unlock()
func locked():
	mutex.lock()
	mutex.unlock()
func reads():
	for i in 1200:
		FileAccess.get_file_as_string("res://bench.gd")
func spawn():
	OS.execute("/usr/bin/sleep", ["0.02"])
func _initialize():
	run.call_deferred()
func run():
	var mode = OS.get_cmdline_user_args()[0]
	var result = 0
	for n in 110:
		if mode == "locked":
			worker.start(hold)
			ready.wait()
		match mode:
			"compute": result = compute()
			"pause": pause()
			"locked": locked()
			"reads": reads()
			"spawn": spawn()
		if mode == "locked":
			worker.wait_to_finish()
		await process_frame
	print(result)
	quit()
