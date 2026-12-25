; A module written by hand that uses one operation, `message`, and not
; `exec`. `cargo xtask abi-test` links it against a pack in both link modes
; and fails if the program holds a symbol of `exec`: a program keeps only
; what its scenario reaches. The scenario:
;
;   message "Hello"
;
; The task puts the target triple, the data layout and abi.ll of the pack
; before it, as for abi.ll of this directory.

%pos = type { ptr, i64, i64, i64 }
%arg = type { ptr, i64, i64, ptr, i64, ptr, i64 }
%step = type { i64, ptr, i64, i64, ptr, i64, ptr, i64, ptr, ptr, i64, ptr, i64, i64 }
%program = type { ptr, i64, ptr, i64, i64, ptr, i64, ptr, ptr, i64, ptr, i64, ptr, i64, ptr, i64, ptr, ptr, i64, ptr, i64, ptr, ptr, i64 }

@s.file = private unnamed_addr constant [8 x i8] c"main.rcl"
@s.text = private unnamed_addr constant [4 x i8] c"text"
@s.hello = private unnamed_addr constant [5 x i8] c"Hello"

@positions = private constant [2 x %pos] [
  %pos { ptr @s.file, i64 8, i64 1, i64 1 },
  %pos { ptr @s.file, i64 8, i64 1, i64 9 }
]

@args.message = private constant [1 x %arg] [
  %arg { ptr @s.text, i64 4, i64 1, ptr @arg.text, i64 0, ptr null, i64 0 }
]

@steps = private constant [1 x %step] [
  %step { i64 1, ptr @rcl_op_message, i64 0, i64 0, ptr @args.message, i64 1, ptr null, i64 0, ptr null, ptr null, i64 0, ptr null, i64 0, i64 0 }
]

@program = private constant %program {
  ptr @positions, i64 2,
  ptr null, i64 0,
  i64 0,
  ptr @steps, i64 1,
  ptr null,
  ptr null, i64 0,
  ptr null, i64 0, ptr null, i64 0, ptr null, i64 0,
  ptr null, ptr null, i64 0, ptr null, i64 0, ptr null,
  ptr null, i64 0
}

define i32 @main(i32 %argc, ptr %argv) {
entry:
  call void @rcl_abi_1()
  %status = call i32 @rcl_run(i32 %argc, ptr %argv, ptr @program)
  ret i32 %status
}

; "Hello"
define internal i32 @arg.text(ptr %ctx, ptr %frame, ptr %out) {
entry:
  call void @rcl_v_str(ptr @s.hello, i64 5, ptr %out)
  ret i32 0
}
