; A module written by hand in the place of `runcil build`. It calls every
; function of the C interface, version 1. `cargo xtask abi-test` links it
; with the bitcode of the runtime and runs it. The scenario:
;
;   primary param name: string = "world"
;   param count: int = 2
;
;   values:
;       greeting = "Hello, " + name
;
;   message greeting
;
;   exec ["sh", "-c", "printf '%s' \"$1\"", "sh", greeting] as shown:
;       when: not (count + 1 == 4) and count != 0
;       description: "Print $(name)"
;       readOnly: true
;
;   output [shown.text, shown.exitCode, count + 1, true, null]
;
; The target triple and the data layout are added by the task, from the
; bitcode of the runtime.

%v = type { i64, i64 }
%pos = type { ptr, i64, i64, i64 }
%arg = type { ptr, i64, i64, ptr }
%step = type { i64, ptr, i64, i64, ptr, ptr, ptr, i64, ptr }
%param = type { ptr, i64, ptr, i64, ptr, i64, ptr, i64, ptr, i64, i64, i64, ptr }
%program = type { ptr, i64, ptr, i64, i64, ptr, i64, ptr }

declare void @rcl_abi_1()
declare i32 @rcl_run(i32, ptr, ptr)
declare void @rcl_v_null(ptr)
declare void @rcl_v_bool(i32, ptr)
declare void @rcl_v_int(i64, ptr)
declare void @rcl_v_str(ptr, i64, ptr)
declare void @rcl_v_copy(ptr, ptr)
declare void @rcl_v_drop(ptr)
declare void @rcl_list_new(ptr, i64, ptr)
declare ptr @rcl_frame_get(ptr, i64, i64)
declare i32 @rcl_v_truth(ptr)
declare void @rcl_eq(ptr, ptr, ptr)
declare void @rcl_ne(ptr, ptr, ptr)
declare void @rcl_not(ptr, ptr)
declare i32 @rcl_int_add(ptr, i32, ptr, ptr, ptr)
declare void @rcl_str_concat(ptr, ptr, ptr)
declare i32 @rcl_str_build(ptr, i32, ptr, i64, ptr)
declare void @rcl_rec_get(ptr, i64, ptr)
@rcl_op_message = external global { ptr, ptr }
@rcl_op_exec = external global { ptr, ptr }

@s.file = private unnamed_addr constant [8 x i8] c"main.rcl"
@s.name = private unnamed_addr constant [4 x i8] c"name"
@s.count = private unnamed_addr constant [5 x i8] c"count"
@s.string = private unnamed_addr constant [6 x i8] c"string"
@s.int = private unnamed_addr constant [3 x i8] c"int"
@s.world.text = private unnamed_addr constant [7 x i8] c"\22world\22"
@s.two = private unnamed_addr constant [1 x i8] c"2"
@s.doc = private unnamed_addr constant [19 x i8] c"Who to greet today."
@s.world = private unnamed_addr constant [5 x i8] c"world"
@s.hello = private unnamed_addr constant [7 x i8] c"Hello, "
@s.text = private unnamed_addr constant [4 x i8] c"text"
@s.cmd = private unnamed_addr constant [3 x i8] c"cmd"
@s.readOnly = private unnamed_addr constant [8 x i8] c"readOnly"
@s.sh = private unnamed_addr constant [2 x i8] c"sh"
@s.c = private unnamed_addr constant [2 x i8] c"-c"
@s.script = private unnamed_addr constant [16 x i8] c"printf '%s' \22$1\22"
@s.print = private unnamed_addr constant [6 x i8] c"Print "

@positions = private constant [8 x %pos] [
  %pos { ptr @s.file, i64 8, i64 1, i64 1 },
  %pos { ptr @s.file, i64 8, i64 7, i64 1 },
  %pos { ptr @s.file, i64 8, i64 9, i64 1 },
  %pos { ptr @s.file, i64 8, i64 10, i64 17 },
  %pos { ptr @s.file, i64 8, i64 9, i64 6 },
  %pos { ptr @s.file, i64 8, i64 12, i64 15 },
  %pos { ptr @s.file, i64 8, i64 5, i64 5 },
  %pos { ptr @s.file, i64 8, i64 14, i64 41 }
]

@params = private constant [2 x %param] [
  %param { ptr @s.name, i64 4, ptr @s.name, i64 4, ptr @s.string, i64 6, ptr @s.world.text, i64 7, ptr @s.doc, i64 19, i64 1, i64 0, ptr @default.name },
  %param { ptr @s.count, i64 5, ptr @s.count, i64 5, ptr @s.int, i64 3, ptr @s.two, i64 1, ptr null, i64 0, i64 0, i64 1, ptr @default.count }
]

@args.message = private constant [1 x %arg] [
  %arg { ptr @s.text, i64 4, i64 1, ptr @arg.text }
]

@args.exec = private constant [2 x %arg] [
  %arg { ptr @s.cmd, i64 3, i64 4, ptr @arg.cmd },
  %arg { ptr @s.readOnly, i64 8, i64 5, ptr @arg.readOnly }
]

@steps = private constant [3 x %step] [
  %step { i64 0, ptr null, i64 6, i64 2, ptr null, ptr null, ptr null, i64 0, ptr @value.greeting },
  %step { i64 1, ptr @rcl_op_message, i64 1, i64 0, ptr null, ptr null, ptr @args.message, i64 1, ptr null },
  %step { i64 1, ptr @rcl_op_exec, i64 2, i64 4, ptr @guard, ptr @description, ptr @args.exec, i64 2, ptr null }
]

@program = private constant %program {
  ptr @positions, i64 8,
  ptr @params, i64 2,
  i64 4,
  ptr @steps, i64 3,
  ptr @output
}

define i32 @main(i32 %argc, ptr %argv) {
entry:
  call void @rcl_abi_1()
  %status = call i32 @rcl_run(i32 %argc, ptr %argv, ptr @program)
  ret i32 %status
}

define internal i32 @default.name(ptr %ctx, ptr %frame, ptr %out) {
entry:
  call void @rcl_v_str(ptr @s.world, i64 5, ptr %out)
  ret i32 0
}

define internal i32 @default.count(ptr %ctx, ptr %frame, ptr %out) {
entry:
  call void @rcl_v_int(i64 2, ptr %out)
  ret i32 0
}

; greeting = "Hello, " + name
define internal i32 @value.greeting(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %t0 = alloca %v
  store %v zeroinitializer, ptr %t0
  call void @rcl_v_str(ptr @s.hello, i64 7, ptr %t0)
  %name = call ptr @rcl_frame_get(ptr %frame, i64 0, i64 0)
  call void @rcl_str_concat(ptr %t0, ptr %name, ptr %out)
  call void @rcl_v_drop(ptr %t0)
  ret i32 0
}

; message greeting
define internal i32 @arg.text(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %greeting = call ptr @rcl_frame_get(ptr %frame, i64 0, i64 2)
  call void @rcl_v_copy(ptr %greeting, ptr %out)
  ret i32 0
}

; ["sh", "-c", "printf '%s' \"$1\"", "sh", greeting]
define internal i32 @arg.cmd(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %items = alloca [5 x %v]
  store [5 x %v] zeroinitializer, ptr %items
  %i0 = getelementptr [5 x %v], ptr %items, i64 0, i64 0
  %i1 = getelementptr [5 x %v], ptr %items, i64 0, i64 1
  %i2 = getelementptr [5 x %v], ptr %items, i64 0, i64 2
  %i3 = getelementptr [5 x %v], ptr %items, i64 0, i64 3
  %i4 = getelementptr [5 x %v], ptr %items, i64 0, i64 4
  call void @rcl_v_str(ptr @s.sh, i64 2, ptr %i0)
  call void @rcl_v_str(ptr @s.c, i64 2, ptr %i1)
  call void @rcl_v_str(ptr @s.script, i64 16, ptr %i2)
  call void @rcl_v_str(ptr @s.sh, i64 2, ptr %i3)
  %greeting = call ptr @rcl_frame_get(ptr %frame, i64 0, i64 2)
  call void @rcl_v_copy(ptr %greeting, ptr %i4)
  call void @rcl_list_new(ptr %items, i64 5, ptr %out)
  call void @rcl_v_drop(ptr %i0)
  call void @rcl_v_drop(ptr %i1)
  call void @rcl_v_drop(ptr %i2)
  call void @rcl_v_drop(ptr %i3)
  call void @rcl_v_drop(ptr %i4)
  ret i32 0
}

; readOnly: true
define internal i32 @arg.readOnly(ptr %ctx, ptr %frame, ptr %out) {
entry:
  call void @rcl_v_bool(i32 1, ptr %out)
  ret i32 0
}

; not (count + 1 == 4) and count != 0
define internal i32 @guard(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %t0 = alloca %v
  %t1 = alloca %v
  %t2 = alloca %v
  %t3 = alloca %v
  store %v zeroinitializer, ptr %t0
  store %v zeroinitializer, ptr %t1
  store %v zeroinitializer, ptr %t2
  store %v zeroinitializer, ptr %t3
  %count = call ptr @rcl_frame_get(ptr %frame, i64 0, i64 1)
  call void @rcl_v_int(i64 1, ptr %t0)
  %sum = call i32 @rcl_int_add(ptr %ctx, i32 3, ptr %count, ptr %t0, ptr %t1)
  %failed = icmp ne i32 %sum, 0
  br i1 %failed, label %exit, label %compare

compare:
  call void @rcl_v_int(i64 4, ptr %t0)
  call void @rcl_eq(ptr %t1, ptr %t0, ptr %t2)
  call void @rcl_not(ptr %t2, ptr %t3)
  %left = call i32 @rcl_v_truth(ptr %t3)
  %short = icmp eq i32 %left, 0
  br i1 %short, label %false, label %right

false:
  call void @rcl_v_bool(i32 0, ptr %out)
  br label %exit

right:
  call void @rcl_v_int(i64 0, ptr %t0)
  call void @rcl_ne(ptr %count, ptr %t0, ptr %out)
  br label %exit

exit:
  %status = phi i32 [ %sum, %entry ], [ 0, %false ], [ 0, %right ]
  call void @rcl_v_drop(ptr %t0)
  call void @rcl_v_drop(ptr %t1)
  call void @rcl_v_drop(ptr %t2)
  call void @rcl_v_drop(ptr %t3)
  ret i32 %status
}

; "Print $(name)"
define internal i32 @description(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %parts = alloca [2 x %v]
  store [2 x %v] zeroinitializer, ptr %parts
  %p0 = getelementptr [2 x %v], ptr %parts, i64 0, i64 0
  %p1 = getelementptr [2 x %v], ptr %parts, i64 0, i64 1
  call void @rcl_v_str(ptr @s.print, i64 6, ptr %p0)
  %name = call ptr @rcl_frame_get(ptr %frame, i64 0, i64 0)
  call void @rcl_v_copy(ptr %name, ptr %p1)
  %status = call i32 @rcl_str_build(ptr %ctx, i32 2, ptr %parts, i64 2, ptr %out)
  call void @rcl_v_drop(ptr %p0)
  call void @rcl_v_drop(ptr %p1)
  ret i32 %status
}

; [shown.text, shown.exitCode, count + 1, true, null]
define internal i32 @output(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %items = alloca [5 x %v]
  %one = alloca %v
  store [5 x %v] zeroinitializer, ptr %items
  store %v zeroinitializer, ptr %one
  %i0 = getelementptr [5 x %v], ptr %items, i64 0, i64 0
  %i1 = getelementptr [5 x %v], ptr %items, i64 0, i64 1
  %i2 = getelementptr [5 x %v], ptr %items, i64 0, i64 2
  %i3 = getelementptr [5 x %v], ptr %items, i64 0, i64 3
  %i4 = getelementptr [5 x %v], ptr %items, i64 0, i64 4
  %shown = call ptr @rcl_frame_get(ptr %frame, i64 0, i64 3)
  call void @rcl_rec_get(ptr %shown, i64 12, ptr %i0)
  call void @rcl_rec_get(ptr %shown, i64 11, ptr %i1)
  %count = call ptr @rcl_frame_get(ptr %frame, i64 0, i64 1)
  call void @rcl_v_int(i64 1, ptr %one)
  %sum = call i32 @rcl_int_add(ptr %ctx, i32 7, ptr %count, ptr %one, ptr %i2)
  %failed = icmp ne i32 %sum, 0
  br i1 %failed, label %exit, label %rest

rest:
  call void @rcl_v_bool(i32 1, ptr %i3)
  call void @rcl_v_null(ptr %i4)
  call void @rcl_list_new(ptr %items, i64 5, ptr %out)
  br label %exit

exit:
  %status = phi i32 [ %sum, %entry ], [ 0, %rest ]
  call void @rcl_v_drop(ptr %one)
  call void @rcl_v_drop(ptr %i0)
  call void @rcl_v_drop(ptr %i1)
  call void @rcl_v_drop(ptr %i2)
  call void @rcl_v_drop(ptr %i3)
  call void @rcl_v_drop(ptr %i4)
  ret i32 %status
}
