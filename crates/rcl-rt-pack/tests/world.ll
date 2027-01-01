; A program of two cases for the world protocol. Only a pack of the variant
; `test` runs it on a scripted host; `cargo xtask abi-test --variant test`
; starts it with RUNCIL_WORLD and stands for the machines.
;
; Case 0 is the example of conformance/README.md, "Built programs":
;
;   exec "systemctl restart app" as restart:
;       policy.attempts: 2
;       policy.delay: 5s
;
;   output: restart.attempts
;
; Case 1 works on a session without a declaration, which the harness opens
; and closes (sessions.md, section 1.2):
;
;   sudo.exec "systemctl restart app"
;
; As a generated module, it gives `exec` the defaults that the checker
; binds: okCodes: [0] and readOnly: false.

%v = type { i64, i64 }
%pos = type { ptr, i64, i64, i64 }
%arg = type { ptr, i64, i64, ptr, i64, ptr, i64 }
%prop = type { i64, i64, ptr, ptr, i64, ptr }
%step = type { i64, ptr, i64, i64, ptr, i64, ptr, i64, ptr, ptr, i64, ptr, i64, i64 }
%session = type { i64, ptr, i64, ptr, ptr, ptr, i64, ptr, i64 }
%program = type { ptr, i64, ptr, i64, i64, ptr, i64, ptr, ptr, i64, ptr, i64, ptr, i64, ptr, i64, ptr, ptr, i64, ptr, i64, ptr, ptr, i64 }

@s.file = private unnamed_addr constant [8 x i8] c"main.rcl"
@s.cmd = private unnamed_addr constant [3 x i8] c"cmd"
@s.okCodes = private unnamed_addr constant [7 x i8] c"okCodes"
@s.readOnly = private unnamed_addr constant [8 x i8] c"readOnly"
@s.systemctl = private unnamed_addr constant [9 x i8] c"systemctl"
@s.restart = private unnamed_addr constant [7 x i8] c"restart"
@s.app = private unnamed_addr constant [3 x i8] c"app"
@s.sudo = private unnamed_addr constant [4 x i8] c"sudo"

@positions = private constant [5 x %pos] [
  %pos { ptr @s.file, i64 8, i64 1, i64 1 },
  %pos { ptr @s.file, i64 8, i64 1, i64 6 },
  %pos { ptr @s.file, i64 8, i64 2, i64 22 },
  %pos { ptr @s.file, i64 8, i64 3, i64 19 },
  %pos { ptr @s.file, i64 8, i64 5, i64 9 }
]

@args.exec = private constant [3 x %arg] [
  %arg { ptr @s.cmd, i64 3, i64 1, ptr @arg.cmd, i64 0, ptr null, i64 0 },
  %arg { ptr @s.okCodes, i64 7, i64 0, ptr @arg.okCodes, i64 0, ptr null, i64 0 },
  %arg { ptr @s.readOnly, i64 8, i64 0, ptr @arg.readOnly, i64 0, ptr null, i64 0 }
]

; The keys come from `properties` of abi.json: policy.attempts = 4,
; policy.delay = 5.
@props.exec = private constant [2 x %prop] [
  %prop { i64 4, i64 2, ptr @policy.attempts, ptr null, i64 0, ptr null },
  %prop { i64 5, i64 3, ptr @policy.delay, ptr null, i64 0, ptr null }
]

@steps = private constant [1 x %step] [
  %step { i64 1, ptr @rcl_op_exec, i64 0, i64 1, ptr @args.exec, i64 3, ptr @props.exec, i64 2, ptr null, ptr null, i64 0, ptr null, i64 0, i64 0 }
]

@program = private constant %program {
  ptr @positions, i64 5,
  ptr null, i64 0,
  i64 1,
  ptr @steps, i64 1,
  ptr @output,
  ptr null, i64 0,
  ptr null, i64 0, ptr null, i64 0, ptr null, i64 0,
  ptr null, ptr null, i64 0, ptr null, i64 0, ptr null,
  ptr null, i64 0
}

; The kind comes from `session_kinds` of abi.json: undeclared = 2.
@sessions = private constant [1 x %session] [
  %session { i64 2, ptr @s.sudo, i64 4, ptr @rcl_session_sudo, ptr null, ptr null, i64 0, ptr null, i64 0 }
]

; The key `target` (20) names the row of sudo.
@props.sudo = private constant [1 x %prop] [
  %prop { i64 20, i64 0, ptr null, ptr null, i64 0, ptr @sessions }
]

@steps.sudo = private constant [1 x %step] [
  %step { i64 1, ptr @rcl_op_exec, i64 0, i64 0, ptr @args.exec, i64 3, ptr @props.sudo, i64 1, ptr null, ptr null, i64 0, ptr null, i64 0, i64 0 }
]

@program.sudo = private constant %program {
  ptr @positions, i64 5,
  ptr null, i64 0,
  i64 0,
  ptr @steps.sudo, i64 1,
  ptr null,
  ptr null, i64 0,
  ptr @sessions, i64 1, ptr null, i64 0, ptr null, i64 0,
  ptr null, ptr null, i64 0, ptr null, i64 0, ptr null,
  ptr null, i64 0
}

@cases = private constant [2 x ptr] [ptr @program, ptr @program.sudo]

define i32 @main(i32 %argc, ptr %argv) {
entry:
  call void @rcl_abi_1()
  %status = call i32 @rcl_run_case(i32 %argc, ptr %argv, ptr @cases, i64 2, ptr null)
  ret i32 %status
}

; ["systemctl", "restart", "app"]
define internal i32 @arg.cmd(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %items = alloca [3 x %v]
  store [3 x %v] zeroinitializer, ptr %items
  %i0 = getelementptr [3 x %v], ptr %items, i64 0, i64 0
  %i1 = getelementptr [3 x %v], ptr %items, i64 0, i64 1
  %i2 = getelementptr [3 x %v], ptr %items, i64 0, i64 2
  call void @rcl_v_str(ptr @s.systemctl, i64 9, ptr %i0)
  call void @rcl_v_str(ptr @s.restart, i64 7, ptr %i1)
  call void @rcl_v_str(ptr @s.app, i64 3, ptr %i2)
  call void @rcl_list_new(ptr %items, i64 3, ptr %out)
  call void @rcl_v_drop(ptr %i0)
  call void @rcl_v_drop(ptr %i1)
  call void @rcl_v_drop(ptr %i2)
  ret i32 0
}

; okCodes: [0]
define internal i32 @arg.okCodes(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %items = alloca [1 x %v]
  store [1 x %v] zeroinitializer, ptr %items
  %i0 = getelementptr [1 x %v], ptr %items, i64 0, i64 0
  call void @rcl_v_int(i64 0, ptr %i0)
  call void @rcl_list_new(ptr %items, i64 1, ptr %out)
  call void @rcl_v_drop(ptr %i0)
  ret i32 0
}

; readOnly: false
define internal i32 @arg.readOnly(ptr %ctx, ptr %frame, ptr %out) {
entry:
  call void @rcl_v_bool(i32 0, ptr %out)
  ret i32 0
}

; attempts: 2
define internal i32 @policy.attempts(ptr %ctx, ptr %frame, ptr %out) {
entry:
  call void @rcl_v_int(i64 2, ptr %out)
  ret i32 0
}

; delay: 5s
define internal i32 @policy.delay(ptr %ctx, ptr %frame, ptr %out) {
entry:
  call void @rcl_v_duration(i64 5000000000, ptr %out)
  ret i32 0
}

; restart.attempts: the field 6 of the result of exec.
define internal i32 @output(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %restart = call ptr @rcl_frame_get(ptr %frame, i64 0, i64 0)
  call void @rcl_rec_get(ptr %restart, i64 6, ptr %out)
  ret i32 0
}
